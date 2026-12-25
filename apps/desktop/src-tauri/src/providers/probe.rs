use crate::contracts::{validate_probe_message, AuthHeader, ProbeResponse, ProbeStatus, ProviderKind};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{fmt, time::Duration};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Timeout for one probe attempt (25 s from the shared contract constant).
pub const PROBE_DEADLINE: Duration = Duration::from_millis(crate::contracts::PROBE_TIMEOUT_MS as u64);
/// Grace period for a cancelled runner to observe its signal.
pub const CANCEL_GRACE: Duration = Duration::from_millis(250);

/// Result returned by a [`ProbeRunner`] for one provider verification.
pub type ProbeOutcome = ProbeStatus;

/// Immutable connection snapshot captured for one probe attempt.
///
/// The raw secret is held in [`Zeroizing`] and never appears in `Debug`
/// output, errors, or serialized settings.
#[derive(Clone)]
pub struct ProbeSnapshot {
    pub id: String,
    pub kind: ProviderKind,
    pub model: String,
    pub base_url: Option<String>,
    pub auth_header: AuthHeader,
    pub secret: Zeroizing<String>,
}

impl fmt::Debug for ProbeSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProbeSnapshot")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("auth_header", &self.auth_header)
            .field("secret", &"[redacted]")
            .finish()
    }
}

/// Runs one provider verification against a snapshot connection.
///
/// Implementations must honor `signal` and must never return a failure whose
/// message contains the raw secret. The returned future is boxed so the trait
/// stays dyn-compatible for `Arc<dyn ProbeRunner>`.
pub trait ProbeRunner: Send + Sync {
    fn run_probe(
        &self,
        provider: ProbeSnapshot,
        signal: CancellationToken,
    ) -> BoxFuture<'_, ProbeOutcome>;
}

fn is_failure_code(code: &str) -> bool {
    matches!(code, "AUTH_FAILED" | "UNREACHABLE" | "INCOMPATIBLE" | "TIMEOUT")
}

/// A failure code plus the safe upstream response (if any) from a probe.
pub fn failure_parts(status: &ProbeStatus) -> (&str, Option<&ProbeResponse>) {
    match status {
        ProbeStatus::Failed {
            code, upstream, ..
        } if is_failure_code(code) => (code.as_str(), upstream.as_ref()),
        ProbeStatus::Failed { .. } => ("INCOMPATIBLE", None),
        ProbeStatus::Verified { .. } => ("VERIFIED", None),
    }
}

/// The verified [`ProbeStatus`] for every successful probe.
pub fn verified_status() -> ProbeStatus {
    ProbeStatus::Verified {
        verified: true,
        code: "VERIFIED".into(),
    }
}

/// Builds a failed [`ProbeStatus`], keeping only legal codes and safe
/// upstream response fields.
pub fn failed_status(code: String, upstream: Option<ProbeResponse>) -> ProbeStatus {
    let code = if is_failure_code(&code) {
        code
    } else {
        "INCOMPATIBLE".into()
    };
    ProbeStatus::Failed {
        verified: false,
        code,
        upstream: upstream.filter(|response| {
            (100..=599).contains(&response.status)
                && response
                    .message
                    .as_deref()
                    .is_none_or(|message| validate_probe_message(message).is_some())
        }),
    }
}

/// Returns a [`ProbeStatus`] that satisfies the strict wire contract:
/// unknown failure codes become `INCOMPATIBLE`, and invalid upstream status or
/// message values are dropped rather than emitted.
pub fn sanitize_status(status: &ProbeStatus) -> ProbeStatus {
    match status {
        ProbeStatus::Verified { verified: true, code } if code == "VERIFIED" => verified_status(),
        ProbeStatus::Verified { .. } => failed_status("INCOMPATIBLE".into(), None),
        ProbeStatus::Failed {
            verified: false,
            code,
            upstream,
        } => failed_status(
            code.clone(),
            upstream.as_ref().map(|r| ProbeResponse {
                status: r.status,
                message: r.message.clone(),
            }),
        ),
        ProbeStatus::Failed { .. } => failed_status("INCOMPATIBLE".into(), None),
    }
}

/// Strict wire JSON for the safe [`ProbeStatus`] emitted to the WebView.
///
/// Only the two legal shapes exist:
/// `{"verified":true,"code":"VERIFIED"}` or
/// `{"verified":false,"code":<failure code>,"upstream"?:{"status":<100..=599>,"message"?:<safe>}}`.
/// Invalid internal variants never emit extra fields or unsafe upstream detail.
pub fn probe_message_json(status: &ProbeStatus) -> Value {
    match sanitize_status(status) {
        ProbeStatus::Verified { .. } => json!({"verified": true, "code": "VERIFIED"}),
        ProbeStatus::Failed {
            code, upstream, ..
        } => {
            let mut value = json!({"verified": false, "code": code});
            if let Some(response) = upstream {
                let mut object = json!({"status": response.status});
                if let Some(message) = response.message {
                    object["message"] = json!(message);
                }
                value["upstream"] = object;
            }
            value
        }
    }
}

/// The timeout failure used when the probe deadline expires.
pub fn timeout_status() -> ProbeStatus {
    failed_status("TIMEOUT".into(), None)
}

/// Runs one probe attempt with a hard deadline.
///
/// The [`CancellationToken`] is cancelled when the deadline expires (or when
/// the enclosing future is dropped). A result returned at or after the
/// deadline is never accepted as verified: it becomes the `TIMEOUT` failure.
/// The second tuple element is `true` when the attempt timed out.
pub async fn run_probe_with_deadline(
    worker: &dyn ProbeRunner,
    snapshot: ProbeSnapshot,
    deadline: Duration,
    cancel_grace: Duration,
) -> (ProbeOutcome, bool) {
    let signal = CancellationToken::new();
    let deadline_at = tokio::time::Instant::now() + deadline;
    let probe = worker.run_probe(snapshot, signal.clone());
    tokio::pin!(probe);
    let timed = tokio::time::timeout_at(deadline_at, &mut probe).await;
    match timed {
        Ok(outcome) => {
            if signal.is_cancelled() || tokio::time::Instant::now() >= deadline_at {
                (timeout_status(), true)
            } else {
                (sanitize_status(&outcome), false)
            }
        }
        Err(_) => {
            signal.cancel();
            let grace_at = tokio::time::Instant::now() + cancel_grace;
            let _ = tokio::time::timeout_at(grace_at, &mut probe).await;
            (timeout_status(), true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    struct ScriptedRunner {
        outcome: ProbeOutcome,
        cancelled: Option<Arc<AtomicBool>>,
        delay: Duration,
    }

    fn snapshot() -> ProbeSnapshot {
        ProbeSnapshot {
            id: "p".into(),
            kind: ProviderKind::ClaudeApi,
            model: "m".into(),
            base_url: None,
            auth_header: AuthHeader::XApiKey,
            secret: Zeroizing::new("raw-secret-canary".into()),
        }
    }

    impl ProbeRunner for ScriptedRunner {
        fn run_probe(
            &self,
            _provider: ProbeSnapshot,
            signal: CancellationToken,
        ) -> BoxFuture<'_, ProbeOutcome> {
            let cancelled = self.cancelled.clone();
            let delay = self.delay;
            let outcome = sanitize_status(&self.outcome);
            Box::pin(async move {
                if delay.is_zero() {
                    return outcome;
                }
                tokio::select! {
                    _ = tokio::time::sleep(delay) => outcome,
                    _ = signal.cancelled() => {
                        if let Some(flag) = cancelled {
                            flag.store(true, Ordering::SeqCst);
                        }
                        timeout_status()
                    }
                }
            })
        }
    }

    /// Ignores cancellation and tries to return VERIFIED after the deadline.
    struct LateVerifiedRunner;
    impl ProbeRunner for LateVerifiedRunner {
        fn run_probe(
            &self,
            _provider: ProbeSnapshot,
            _signal: CancellationToken,
        ) -> BoxFuture<'_, ProbeOutcome> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                verified_status()
            })
        }
    }

    #[test]
    fn verified_json_is_strict() {
        assert_eq!(
            probe_message_json(&verified_status()),
            json!({"verified": true, "code": "VERIFIED"})
        );
    }

    #[test]
    fn failed_json_keeps_only_safe_upstream_fields() {
        let with_message = failed_status(
            "AUTH_FAILED".into(),
            Some(ProbeResponse {
                status: 401,
                message: Some("Missing bearer token.".into()),
            }),
        );
        assert_eq!(
            probe_message_json(&with_message),
            json!({
                "verified": false,
                "code": "AUTH_FAILED",
                "upstream": {"status": 401, "message": "Missing bearer token."}
            })
        );
        let status_only = failed_status(
            "INCOMPATIBLE".into(),
            Some(ProbeResponse {
                status: 502,
                message: None,
            }),
        );
        assert_eq!(
            probe_message_json(&status_only),
            json!({"verified": false, "code": "INCOMPATIBLE", "upstream": {"status": 502}})
        );
        assert_eq!(
            probe_message_json(&timeout_status()),
            json!({"verified": false, "code": "TIMEOUT"})
        );
    }

    #[test]
    fn invalid_internal_variants_never_leak_or_emit_extra_fields() {
        let unsafe_message = ProbeStatus::Failed {
            verified: false,
            code: "AUTH_FAILED".into(),
            upstream: Some(ProbeResponse {
                status: 401,
                message: Some("sk-secret123".into()),
            }),
        };
        assert_eq!(
            probe_message_json(&unsafe_message),
            json!({"verified": false, "code": "AUTH_FAILED"})
        );
        let bad_status = ProbeStatus::Failed {
            verified: false,
            code: "TIMEOUT".into(),
            upstream: Some(ProbeResponse {
                status: 42,
                message: None,
            }),
        };
        assert_eq!(
            probe_message_json(&bad_status),
            json!({"verified": false, "code": "TIMEOUT"})
        );
        let bad_verified = ProbeStatus::Verified {
            verified: true,
            code: "OTHER".into(),
        };
        assert_eq!(
            probe_message_json(&bad_verified),
            json!({"verified": false, "code": "INCOMPATIBLE"})
        );
        let unknown_code = ProbeStatus::Failed {
            verified: false,
            code: "UNKNOWN".into(),
            upstream: None,
        };
        assert_eq!(
            probe_message_json(&unknown_code),
            json!({"verified": false, "code": "INCOMPATIBLE"})
        );
        let json = probe_message_json(&unsafe_message);
        assert!(json.get("upstream").is_none());
        assert!(!json.to_string().contains("secret"));
    }

    #[test]
    fn snapshot_debug_redacts_secret() {
        let debug = format!("{:?}", snapshot());
        assert!(!debug.contains("raw-secret-canary"));
        assert!(debug.contains("redacted"));
    }

    #[tokio::test]
    async fn successful_probe_before_deadline_returns_sanitized_outcome() {
        let runner = ScriptedRunner {
            outcome: ProbeStatus::Failed {
                verified: false,
                code: "AUTH_FAILED".into(),
                upstream: Some(ProbeResponse {
                    status: 401,
                    message: Some("Invalid x-api-key".into()),
                }),
            },
            cancelled: None,
            delay: Duration::from_millis(5),
        };
        let (outcome, timed_out) = run_probe_with_deadline(
            &runner,
            snapshot(),
            Duration::from_millis(500),
            Duration::from_millis(50),
        )
        .await;
        assert!(!timed_out);
        assert_eq!(
            probe_message_json(&outcome),
            json!({
                "verified": false,
                "code": "AUTH_FAILED",
                "upstream": {"status": 401, "message": "Invalid x-api-key"}
            })
        );
    }

    #[tokio::test]
    async fn deadline_cancels_worker_and_returns_timeout() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let runner = ScriptedRunner {
            outcome: verified_status(),
            cancelled: Some(cancelled.clone()),
            delay: Duration::from_secs(30),
        };
        let (outcome, timed_out) = run_probe_with_deadline(
            &runner,
            snapshot(),
            Duration::from_millis(20),
            Duration::from_millis(100),
        )
        .await;
        assert!(timed_out);
        assert_eq!(
            probe_message_json(&outcome),
            json!({"verified": false, "code": "TIMEOUT"})
        );
        assert!(cancelled.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn verified_result_after_deadline_is_timeout() {
        let (outcome, timed_out) = run_probe_with_deadline(
            &LateVerifiedRunner,
            snapshot(),
            Duration::from_millis(20),
            Duration::from_millis(100),
        )
        .await;
        assert!(timed_out);
        assert_eq!(
            probe_message_json(&outcome),
            json!({"verified": false, "code": "TIMEOUT"})
        );
    }
}
