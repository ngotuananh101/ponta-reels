pub use super::egress::{RelayHeaders, RelayIncoming};
use super::{
    egress::{relay_for_call, EgressError, PinnedDialer, RelayPolicy},
    probe::{failed_status, timeout_status, verified_status},
    ProbeOutcome, ProbeRunner, ProbeSnapshot, PROBE_DEADLINE,
};
use crate::{
    contracts::{AgentResult, AgentTask, ProbeResponse, PROBE_TIMEOUT_MS},
    db::now_ms,
    error::AppError,
};
use axum::{body::Body, response::Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::{future::BoxFuture, stream, StreamExt};
use rand::{rngs::OsRng, RngCore};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

const EDIT_TOOLS: &[&str] = &[
    "mcp__studio__list_sources",
    "mcp__studio__read_source",
    "mcp__studio__write_source",
    "mcp__studio__delete_source",
];
const PROBE_TOOLS: &[&str] = &["mcp__studio__probe_echo"];

#[derive(Debug, thiserror::Error)]
#[error("ATTEMPT_DENIED")]
pub struct AttemptDenied;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProxyRelayError {
    #[error("ATTEMPT_DENIED")]
    AttemptDenied,
    #[error(transparent)]
    Egress(#[from] EgressError),
}

pub struct ProbeFailure {
    pub code: String,
    pub upstream: Option<ProbeResponse>,
}

pub type Reauthorize = Arc<dyn Fn() -> Option<ProbeSnapshot> + Send + Sync>;
type Attempts = Arc<Mutex<HashMap<String, Arc<Attempt>>>>;

struct State {
    diagnostics_finished: bool,
    started: u32,
    remaining: u8,
    in_flight: bool,
    completed: u32,
    edit_failure: Option<String>,
    probe_failure: Option<ProbeFailure>,
    reauthorize: Reauthorize,
}

struct Attempt {
    diagnostic_id: String,
    started_at: Instant,
    model: String,
    probe_deadline: Option<i64>,
    signal: CancellationToken,
    state: Mutex<State>,
}

impl Attempt {
    fn expired(&self) -> bool {
        self.signal.is_cancelled() || self.probe_deadline.is_some_and(|at| now_ms() >= at)
    }
    fn reject(&self) {
        if self.probe_deadline.is_none() {
            self.state
                .lock()
                .unwrap()
                .edit_failure
                .get_or_insert_with(|| "RELAY_REQUEST_REJECTED".into());
        }
    }
    fn record_error(&self, error: EgressError, upstream: Option<ProbeResponse>) {
        let mut state = self.state.lock().unwrap();
        if self.probe_deadline.is_some() {
            let code = match error {
                EgressError::AuthFailed { .. } => "AUTH_FAILED",
                EgressError::Unreachable => "UNREACHABLE",
                EgressError::Incompatible { .. } => "INCOMPATIBLE",
                _ => return,
            };
            state.probe_failure.get_or_insert_with(|| ProbeFailure {
                code: code.into(),
                upstream,
            });
        } else {
            state.edit_failure.get_or_insert_with(|| match error {
                EgressError::AuthFailed {
                    status: Some(status),
                }
                | EgressError::Incompatible { status }
                    if (100..=599).contains(&status) =>
                {
                    format!("PROVIDER_HTTP_{status}")
                }
                EgressError::Unreachable => "PROVIDER_UNREACHABLE".into(),
                _ => "RELAY_REQUEST_REJECTED".into(),
            });
        }
    }
}

pub struct AttemptHandle {
    pub capability: String,
    attempt: Arc<Attempt>,
    attempts: Attempts,
}
impl AttemptHandle {
    pub(crate) fn diagnostic_id(&self) -> &str {
        &self.attempt.diagnostic_id
    }
    /// Install before giving the capability to the launcher. None denies this request.
    pub fn set_reauthorize(&self, check: Reauthorize) {
        self.attempt.state.lock().unwrap().reauthorize = check;
    }
    pub fn close(&self) {
        self.attempt.signal.cancel();
        self.attempts.lock().unwrap().remove(&self.capability);
        let mut state = self.attempt.state.lock().unwrap();
        if !state.diagnostics_finished {
            state.diagnostics_finished = true;
            tracing::info!(target: "ponta_studio::ai::diagnostics",
                attempt_id = %self.attempt.diagnostic_id,
                elapsed_ms = self.attempt.started_at.elapsed().as_millis() as u64,
                started = state.started, completed = state.completed,
                in_flight = state.in_flight, "provider_attempt_finished");
        }
    }
    pub fn completed(&self) -> u32 {
        self.attempt.state.lock().unwrap().completed
    }
    pub fn edit_failure(&self) -> Option<String> {
        self.attempt.state.lock().unwrap().edit_failure.clone()
    }
    pub fn probe_failure(&self) -> Option<ProbeFailure> {
        let state = self.attempt.state.lock().unwrap();
        let failure = state.probe_failure.as_ref()?;
        Some(ProbeFailure {
            code: failure.code.clone(),
            upstream: failure.upstream.as_ref().map(|u| ProbeResponse {
                status: u.status,
                message: u.message.clone(),
            }),
        })
    }
}
impl Drop for AttemptHandle {
    fn drop(&mut self) {
        self.close();
    }
}

// Ownership moves from the pending request into its response stream. Even an
// unpolled body or a dropped relay future releases the single in-flight slot.
struct Call {
    attempt: Arc<Attempt>,
    caller: CancellationToken,
    signal: CancellationToken,
    request: u32,
    started_at: Instant,
    stage: &'static str,
    bytes_received: u64,
}
impl Drop for Call {
    fn drop(&mut self) {
        tracing::info!(target: "ponta_studio::ai::diagnostics",
            attempt_id = %self.attempt.diagnostic_id, request = self.request,
            stage = self.stage, bytes_received = self.bytes_received,
            elapsed_ms = self.started_at.elapsed().as_millis() as u64,
            "provider_request_finished");
        self.signal.cancel();
        self.attempt.state.lock().unwrap().in_flight = false;
    }
}
impl Call {
    fn cancelled(&self) -> bool {
        self.caller.is_cancelled() || self.attempt.expired()
    }
    fn track(mut self, response: Response) -> Response {
        self.stage = "streaming";
        let (parts, body) = response.into_parts();
        let stream = stream::try_unfold(
            (self, body.into_data_stream()),
            |(mut call, mut body)| async move {
                let item = tokio::select! {
                    biased;
                    _ = call.caller.cancelled() => return Err(EgressError::Unreachable),
                    _ = call.signal.cancelled() => return Err(EgressError::Unreachable),
                    item = body.next() => item,
                };
                if call.cancelled() {
                    return Err(EgressError::Unreachable);
                }
                match item {
                    None => {
                        call.stage = "completed";
                        call.attempt.state.lock().unwrap().completed += 1;
                        Ok(None)
                    }
                    Some(Ok(chunk)) => {
                        if call.bytes_received == 0 && !chunk.is_empty() {
                            tracing::info!(target: "ponta_studio::ai::diagnostics",
                                attempt_id = %call.attempt.diagnostic_id, request = call.request,
                                elapsed_ms = call.started_at.elapsed().as_millis() as u64,
                                "provider_first_event");
                        }
                        call.bytes_received += chunk.len() as u64;
                        Ok(Some((chunk, (call, body))))
                    }
                    Some(Err(_)) => {
                        call.stage = "failed";
                        if call.attempt.probe_deadline.is_none() {
                            call.attempt
                                .state
                                .lock()
                                .unwrap()
                                .edit_failure
                                .get_or_insert_with(|| "PROVIDER_STREAM_INTERRUPTED".into());
                        }
                        Err(EgressError::Unreachable)
                    }
                }
            },
        );
        Response::from_parts(parts, Body::from_stream(stream))
    }
}

pub struct ProviderProxy {
    dial: Arc<dyn PinnedDialer>,
    attempts: Attempts,
}
impl ProviderProxy {
    pub fn new(dial: Arc<dyn PinnedDialer>) -> Self {
        Self {
            dial,
            attempts: Attempts::default(),
        }
    }
    pub fn open_run(
        &self,
        conn: ProbeSnapshot,
        signal: CancellationToken,
    ) -> Result<AttemptHandle, AttemptDenied> {
        self.open(conn, None, signal)
    }
    pub fn open_probe(
        &self,
        conn: ProbeSnapshot,
        deadline: i64,
        signal: CancellationToken,
    ) -> Result<AttemptHandle, AttemptDenied> {
        self.open(conn, Some(deadline), signal)
    }
    fn open(
        &self,
        conn: ProbeSnapshot,
        probe_deadline: Option<i64>,
        parent: CancellationToken,
    ) -> Result<AttemptHandle, AttemptDenied> {
        if parent.is_cancelled() {
            return Err(AttemptDenied);
        }
        let until = probe_deadline
            .map(|deadline| {
                let remaining = deadline
                    .checked_sub(now_ms())
                    .filter(|d| (1..=PROBE_TIMEOUT_MS).contains(d))
                    .ok_or(AttemptDenied)?;
                Ok(Instant::now() + Duration::from_millis(remaining as u64))
            })
            .transpose()?;
        let signal = parent.child_token();
        let mut bytes = [0; 32];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| AttemptDenied)?;
        let capability = URL_SAFE_NO_PAD.encode(bytes);
        let attempt = Arc::new(Attempt {
            diagnostic_id: crate::db::new_id(),
            started_at: Instant::now(),
            model: conn.model.clone(),
            probe_deadline,
            signal: signal.clone(),
            state: Mutex::new(State {
                diagnostics_finished: false,
                started: 0,
                remaining: if probe_deadline.is_some() { 4 } else { 12 },
                in_flight: false,
                completed: 0,
                edit_failure: None,
                probe_failure: None,
                reauthorize: Arc::new(move || Some(conn.clone())),
            }),
        });
        self.attempts
            .lock()
            .unwrap()
            .insert(capability.clone(), attempt.clone());
        // Edit capabilities live only for the owning handle and its cancellation token.
        if let Some(until) = until {
            let attempts = Arc::downgrade(&self.attempts);
            let key = capability.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = signal.cancelled() => (),
                    _ = sleep_until(until) => signal.cancel(),
                }
                if let Some(registry) = attempts.upgrade() {
                    registry.lock().unwrap().remove(&key);
                }
            });
        }
        Ok(AttemptHandle {
            capability,
            attempt,
            attempts: self.attempts.clone(),
        })
    }

    pub async fn relay(
        &self,
        capability: &str,
        incoming: RelayIncoming,
        caller: CancellationToken,
    ) -> Result<Response, ProxyRelayError> {
        let attempt = self
            .attempts
            .lock()
            .unwrap()
            .get(capability)
            .cloned()
            .ok_or(ProxyRelayError::AttemptDenied)?;
        let (check, request) = {
            let mut state = attempt.state.lock().unwrap();
            if attempt.expired() || caller.is_cancelled() || state.in_flight || state.remaining == 0
            {
                drop(state);
                attempt.reject();
                return Err(ProxyRelayError::AttemptDenied);
            }
            state.remaining -= 1;
            state.in_flight = true;
            state.started += 1;
            (state.reauthorize.clone(), state.started)
        };
        let mut call = Call {
            attempt: attempt.clone(),
            caller,
            signal: attempt.signal.child_token(),
            request,
            started_at: Instant::now(),
            stage: "waiting_for_upstream",
            bytes_received: 0,
        };
        let Some(conn) = check().filter(|c| c.model == attempt.model && !call.cancelled()) else {
            attempt.reject();
            return Err(ProxyRelayError::AttemptDenied);
        };
        let upstream = Mutex::new(None);
        let capture = |status, message: Option<&[u8]>| {
            *upstream.lock().unwrap() = Some(ProbeResponse {
                status,
                message: message
                    .and_then(|m| std::str::from_utf8(m).ok())
                    .map(str::to_owned),
            });
            None
        };
        let policy = if attempt.probe_deadline.is_some() {
            RelayPolicy {
                tool_names: PROBE_TOOLS,
                on_probe_response: Some(&capture),
            }
        } else {
            RelayPolicy {
                tool_names: EDIT_TOOLS,
                on_probe_response: None,
            }
        };
        let span = tracing::info_span!(target: "ponta_studio::ai::diagnostics",
            "provider_request", attempt_id = %attempt.diagnostic_id, request);
        let result = relay_for_call(
            &incoming.body,
            &incoming.headers,
            &conn,
            &policy,
            self.dial.as_ref(),
            call.signal.clone(),
            &call.caller,
        )
        .instrument(span)
        .await;
        if call.cancelled() {
            return Err(ProxyRelayError::AttemptDenied);
        }
        match result {
            Ok(response) => Ok(call.track(response)),
            Err(error) => {
                call.stage = "failed";
                attempt.record_error(error, upstream.into_inner().unwrap());
                Err(error.into())
            }
        }
    }
}

pub type AgentProbeFn = Arc<
    dyn Fn(
            AgentTask,
            String,
            CancellationToken,
        ) -> BoxFuture<'static, Result<AgentResult, AppError>>
        + Send
        + Sync,
>;
pub struct RelayProbeRunner {
    proxy: Arc<ProviderProxy>,
    agent: AgentProbeFn,
}
impl RelayProbeRunner {
    pub fn new(proxy: Arc<ProviderProxy>, agent: AgentProbeFn) -> Self {
        Self { proxy, agent }
    }
}
impl ProbeRunner for RelayProbeRunner {
    fn run_probe(
        &self,
        provider: ProbeSnapshot,
        signal: CancellationToken,
    ) -> BoxFuture<'_, ProbeOutcome> {
        Box::pin(async move {
            let until = Instant::now() + PROBE_DEADLINE;
            let Some(deadline_ms) = now_ms().checked_add(PROBE_TIMEOUT_MS) else {
                return timeout_status();
            };
            let child = signal.child_token();
            let _cancel = child.clone().drop_guard();
            let task = AgentTask::Probe {
                model: provider.model.clone(),
                deadline_ms,
            };
            let Ok(handle) = self.proxy.open_probe(provider, deadline_ms, child.clone()) else {
                return timeout_status();
            };
            let result = tokio::select! {
                biased;
                _ = child.cancelled() => return timeout_status(),
                _ = sleep_until(until) => return timeout_status(),
                result = (self.agent)(task, handle.capability.clone(), child.clone()) => result,
            };
            if child.is_cancelled() || Instant::now() >= until || now_ms() >= deadline_ms {
                return timeout_status();
            }
            match result {
                Ok(AgentResult::Success { delta: None, .. }) if handle.completed() >= 2 => {
                    verified_status()
                }
                Ok(AgentResult::Failure { code }) if code == "TIMEOUT" => timeout_status(),
                Err(error) if error.code == "TIMEOUT" => timeout_status(),
                _ => match handle.probe_failure() {
                    Some(failure) => failed_status(failure.code, failure.upstream),
                    None => failed_status("INCOMPATIBLE".into(), None),
                },
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        egress::{
            tests::{response, snapshot, Fake, DATA},
            DialResponse,
        },
        probe_message_json,
    };
    use super::*;
    use axum::body::to_bytes;
    use futures_util::stream;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn incoming() -> RelayIncoming {
        RelayIncoming {
            headers: Default::default(),
            body: DATA.to_vec(),
        }
    }
    fn token() -> CancellationToken {
        CancellationToken::new()
    }
    fn deadline() -> i64 {
        now_ms() + 20000
    }
    async fn call(proxy: &ProviderProxy, cap: &str) -> Result<Response, ProxyRelayError> {
        proxy.relay(cap, incoming(), token()).await
    }
    async fn finish(response: Response) {
        assert_eq!(to_bytes(response.into_body(), 100).await.unwrap(), "event");
    }
    #[tokio::test]
    async fn separate_scopes_hold_budget_until_eof_or_drop() {
        let fake = Arc::new(Fake::default());
        let proxy = ProviderProxy::new(fake.clone());
        let run = proxy.open_run(snapshot(), token()).unwrap();
        let probe = proxy.open_probe(snapshot(), deadline(), token()).unwrap();
        assert_ne!(run.capability, probe.capability);
        for (attempt, limit) in [(&run, 12), (&probe, 4)] {
            let cap = &attempt.capability;
            assert_eq!(cap.len(), 43);
            assert_eq!(URL_SAFE_NO_PAD.decode(cap).unwrap().len(), 32);
            let first = call(&proxy, cap).await.unwrap();
            assert_eq!(
                call(&proxy, cap).await.unwrap_err(),
                ProxyRelayError::AttemptDenied
            );
            assert_eq!(attempt.completed(), 0);
            drop(first);
            for i in 1..limit {
                finish(call(&proxy, cap).await.unwrap()).await;
                assert_eq!(attempt.completed(), i);
            }
            assert_eq!(
                call(&proxy, cap).await.unwrap_err(),
                ProxyRelayError::AttemptDenied
            );
        }
        assert_eq!(fake.requests.lock().unwrap().len(), 16);
    }
    #[tokio::test]
    async fn staged_tools_do_not_cross_attempts() {
        let proxy = ProviderProxy::new(Arc::new(Fake::default()));
        let run = proxy.open_run(snapshot(), token()).unwrap();
        let probe = proxy.open_probe(snapshot(), deadline(), token()).unwrap();
        for (attempt, name, ok) in [
            (&run, "list_sources", true),
            (&run, "read_source", true),
            (&run, "write_source", true),
            (&run, "delete_source", true),
            (&run, "probe_echo", false),
            (&probe, "probe_echo", true),
            (&probe, "write_source", false),
        ] {
            let mut req = incoming();
            req.body = json!({
                "model":"demo", "stream":true, "messages":[],
                "tools":[{"name":format!("mcp__studio__{name}"),"input_schema":{}}]
            })
            .to_string()
            .into_bytes();
            assert_eq!(
                proxy.relay(&attempt.capability, req, token()).await.is_ok(),
                ok
            );
        }
        assert_eq!(
            run.edit_failure().as_deref(),
            Some("RELAY_REQUEST_REJECTED")
        );
    }
    #[tokio::test]
    async fn invalid_unknown_closed_cancelled_and_expired_never_dial() {
        let fake = Arc::new(Fake::default());
        let proxy = ProviderProxy::new(fake.clone());
        for at in [i64::MIN, 0, now_ms(), now_ms() + 130000] {
            assert!(proxy.open_probe(snapshot(), at, token()).is_err());
        }
        let cancelled = token();
        cancelled.cancel();
        assert!(proxy.open_run(snapshot(), cancelled.clone()).is_err());
        assert!(proxy.open_probe(snapshot(), deadline(), cancelled).is_err());
        let expired = proxy
            .open_probe(snapshot(), now_ms() + 30, token())
            .unwrap();
        let closed = proxy.open_run(snapshot(), token()).unwrap();
        closed.close();
        let dropped = proxy
            .open_probe(snapshot(), deadline(), token())
            .unwrap()
            .capability
            .clone();
        let parent = token();
        let aborted = proxy
            .open_probe(snapshot(), deadline(), parent.clone())
            .unwrap();
        parent.cancel();
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        for cap in [
            "unknown",
            &expired.capability,
            &closed.capability,
            &dropped,
            &aborted.capability,
        ] {
            assert_eq!(
                call(&proxy, cap).await.unwrap_err(),
                ProxyRelayError::AttemptDenied
            );
        }
        assert!(fake.requests.lock().unwrap().is_empty());
        assert!(expired.attempt.signal.is_cancelled());
    }
    #[tokio::test]
    async fn reauthorization_runs_each_time_and_rejects_stale_or_wrong_model() {
        let fake = Arc::new(Fake::default());
        let proxy = ProviderProxy::new(fake.clone());
        let run = proxy.open_run(snapshot(), token()).unwrap();
        let calls = AtomicUsize::new(0);
        run.set_reauthorize(Arc::new(move || {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Some(snapshot()),
                1 => None,
                _ => {
                    let mut p = snapshot();
                    p.model = "changed".into();
                    Some(p)
                }
            }
        }));
        finish(call(&proxy, &run.capability).await.unwrap()).await;
        for _ in 0..2 {
            assert_eq!(
                call(&proxy, &run.capability).await.unwrap_err(),
                ProxyRelayError::AttemptDenied
            );
        }
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
        assert_eq!(
            run.edit_failure().as_deref(),
            Some("RELAY_REQUEST_REJECTED")
        );
    }
    #[tokio::test]
    async fn caller_and_attempt_abort_do_not_complete() {
        let proxy = ProviderProxy::new(Arc::new(Fake::default()));
        let run = proxy.open_run(snapshot(), token()).unwrap();
        let caller = token();
        let res = proxy
            .relay(&run.capability, incoming(), caller.clone())
            .await
            .unwrap();
        caller.cancel();
        assert!(to_bytes(res.into_body(), 100).await.is_err());
        let res = call(&proxy, &run.capability).await.unwrap();
        run.close();
        assert!(to_bytes(res.into_body(), 100).await.is_err());
        assert_eq!(run.completed(), 0);
        assert_eq!(run.edit_failure(), None);
    }
    #[tokio::test]
    async fn caller_cancelled_during_dns_never_dials() {
        let caller = token();
        let mut fake = Fake::default();
        fake.cancel_on_resolve = Some(caller.clone());
        let fake = Arc::new(fake);
        let proxy = ProviderProxy::new(fake.clone());
        let run = proxy.open_run(snapshot(), token()).unwrap();
        let result = proxy.relay(&run.capability, incoming(), caller).await;
        assert_eq!(result.unwrap_err(), ProxyRelayError::AttemptDenied);
        assert!(fake.requests.lock().unwrap().is_empty());
        assert_eq!(run.completed(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn long_edit_stream_can_finish_and_start_another_turn() {
        let fake = Fake::once(DialResponse {
            status: 200,
            content_type: "text/event-stream".into(),
            body: Box::pin(stream::once(async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(bytes::Bytes::from_static(b"event"))
            })),
        });
        let proxy = ProviderProxy::new(Arc::new(fake));
        let run = proxy.open_run(snapshot(), token()).unwrap();
        finish(call(&proxy, &run.capability).await.unwrap()).await;
        finish(call(&proxy, &run.capability).await.unwrap()).await;
        assert_eq!(run.completed(), 2);
    }

    #[tokio::test]
    async fn dropping_attempt_interrupts_a_pending_stream() {
        let fake = Fake::once(DialResponse {
            status: 200,
            content_type: "text/event-stream".into(),
            body: Box::pin(stream::pending()),
        });
        let proxy = ProviderProxy::new(Arc::new(fake));
        let run = proxy.open_run(snapshot(), token()).unwrap();
        let response = call(&proxy, &run.capability).await.unwrap();
        let read = to_bytes(response.into_body(), 100);
        tokio::pin!(read);
        assert!(futures_util::poll!(&mut read).is_pending());
        drop(run);
        assert!(tokio::time::timeout(Duration::from_secs(1), read)
            .await
            .unwrap()
            .is_err());
    }

    #[tokio::test]
    async fn stream_failure_releases_slot_without_completion() {
        let fake = Fake::once(DialResponse {
            status: 200,
            content_type: "text/event-stream".into(),
            body: Box::pin(stream::iter([Err(EgressError::Unreachable)])),
        });
        let proxy = ProviderProxy::new(Arc::new(fake));
        let run = proxy.open_run(snapshot(), token()).unwrap();
        assert!(to_bytes(
            call(&proxy, &run.capability).await.unwrap().into_body(),
            100
        )
        .await
        .is_err());
        assert_eq!(run.completed(), 0);
        assert_eq!(
            run.edit_failure().as_deref(),
            Some("PROVIDER_STREAM_INTERRUPTED")
        );
        finish(call(&proxy, &run.capability).await.unwrap()).await;
    }
    #[tokio::test]
    async fn failures_keep_only_status_for_edit_and_safe_detail_for_probe() {
        for (status, edit, probe) in [
            (401, "PROVIDER_HTTP_401", "AUTH_FAILED"),
            (403, "PROVIDER_HTTP_403", "AUTH_FAILED"),
            (502, "PROVIDER_HTTP_502", "INCOMPATIBLE"),
            (0, "PROVIDER_UNREACHABLE", "UNREACHABLE"),
        ] {
            for is_probe in [true, false] {
                let fake = if status == 0 {
                    Fake::with_result(Err(EgressError::Unreachable))
                } else {
                    Fake::once(response(
                        status,
                        "application/json",
                        br#"{"message":"Model access denied."}"#.to_vec(),
                    ))
                };
                let proxy = ProviderProxy::new(Arc::new(fake));
                let handle = if is_probe {
                    proxy.open_probe(snapshot(), deadline(), token())
                } else {
                    proxy.open_run(snapshot(), token())
                }
                .unwrap();
                assert!(call(&proxy, &handle.capability).await.is_err());
                assert_eq!(handle.completed(), 0);
                if is_probe {
                    let fail = handle.probe_failure().unwrap();
                    assert_eq!(fail.code, probe);
                    assert_eq!(
                        fail.upstream.map(|u| (u.status, u.message)),
                        (status != 0).then_some((status, Some("Model access denied.".into())))
                    );
                    assert_eq!(handle.edit_failure(), None);
                } else {
                    assert_eq!(handle.edit_failure().as_deref(), Some(edit));
                    assert!(handle.probe_failure().is_none());
                }
            }
        }
    }
    #[tokio::test]
    async fn runner_requires_two_clean_calls_without_delta_and_revokes_after_return() {
        for (calls, delta, code) in [
            (1, false, "INCOMPATIBLE"),
            (2, true, "INCOMPATIBLE"),
            (2, false, "VERIFIED"),
        ] {
            let proxy = Arc::new(ProviderProxy::new(Arc::new(Fake::default())));
            let saved = Arc::new(Mutex::new(None));
            let record = saved.clone();
            let p = proxy.clone();
            let start = now_ms();
            let runner = RelayProbeRunner::new(
                proxy.clone(),
                Arc::new(move |task, cap, signal| {
                    let p = p.clone();
                    *record.lock().unwrap() = Some((cap.clone(), signal));
                    Box::pin(async move {
                        let AgentTask::Probe { model, deadline_ms } = task else {
                            panic!()
                        };
                        assert_eq!(model, "demo");
                        assert!((start + 25000..=now_ms() + 25000).contains(&deadline_ms));
                        for _ in 0..calls {
                            finish(call(&p, &cap).await.unwrap()).await;
                        }
                        Ok(AgentResult::Success {
                            delta: delta.then(Default::default),
                            usage: None,
                        })
                    })
                }),
            );
            let result = runner.run_probe(snapshot(), token()).await;
            assert_eq!(probe_message_json(&result)["code"], code);
            let (cap, signal) = saved.lock().unwrap().take().unwrap();
            assert!(signal.is_cancelled());
            assert!(call(&proxy, &cap).await.is_err());
        }
    }
    #[tokio::test]
    async fn runner_prioritizes_timeout_then_captured_failure_and_discards_agent_errors() {
        for agent_code in ["TIMEOUT", "AGENT_FAILED", "error"] {
            let proxy = Arc::new(ProviderProxy::new(Arc::new(Fake::once(response(
                401,
                "application/json",
                br#"{"message":"DummyKey"}"#.to_vec(),
            )))));
            let runner = RelayProbeRunner::new(
                proxy.clone(),
                Arc::new(move |_, cap, _| {
                    let p = proxy.clone();
                    Box::pin(async move {
                        if agent_code == "error" {
                            return Err(AppError::new("FAILED", "unsafe"));
                        }
                        assert!(call(&p, &cap).await.is_err());
                        Ok(AgentResult::Failure {
                            code: agent_code.into(),
                        })
                    })
                }),
            );
            let result = probe_message_json(&runner.run_probe(snapshot(), token()).await);
            match agent_code {
                "TIMEOUT" => assert_eq!(result, json!({"verified":false,"code":"TIMEOUT"})),
                "error" => assert_eq!(result, json!({"verified":false,"code":"INCOMPATIBLE"})),
                _ => assert_eq!(
                    result,
                    json!({"verified":false,"code":"AUTH_FAILED","upstream":{"status":401}})
                ),
            }
            let cancelled = token();
            cancelled.cancel();
            assert_eq!(
                probe_message_json(&runner.run_probe(snapshot(), cancelled).await)["code"],
                "TIMEOUT"
            );
        }
    }
}
