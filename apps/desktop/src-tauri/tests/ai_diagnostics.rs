mod common;

use axum::body::to_bytes;
use bytes::Bytes;
use futures_util::{future::BoxFuture, stream, StreamExt};
use ponta_studio::{db::now_ms, providers::*};
use std::{
    io::{self, Write},
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
enum Reply {
    PendingHeaders,
    PendingBody,
    PendingAfterEvent,
    Complete,
    Unauthorized,
}
struct Gateway(Reply);
impl PinnedDialer for Gateway {
    fn resolve<'a>(&'a self, _: &'a str, _: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async { Ok(vec![IpAddr::from([1, 1, 1, 1])]) })
    }
    fn dial(
        &self,
        _: DialRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<DialResponse, EgressError>> {
        Box::pin(async move {
            if matches!(self.0, Reply::PendingHeaders) {
                return std::future::pending().await;
            }
            let event =
                stream::once(async { Ok(Bytes::from_static(b"event: ping\ndata: {}\n\n")) });
            Ok(DialResponse {
                status: if matches!(self.0, Reply::Unauthorized) {
                    401
                } else {
                    200
                },
                content_type: "text/event-stream".into(),
                body: match self.0 {
                    Reply::PendingBody => Box::pin(stream::pending()),
                    Reply::PendingAfterEvent => Box::pin(event.chain(stream::pending())),
                    _ => Box::pin(event),
                },
            })
        })
    }
}
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Removing progress events would hide which boundary was waiting at timeout.
// Recording raw requests would expose the synthetic private values checked below.
#[tokio::test(flavor = "current_thread")]
async fn timeout_logs_distinguish_headers_body_and_completed_responses_without_private_data() {
    for (reply, expected, absent) in [
        (
            Reply::PendingHeaders,
            "waiting_for_upstream",
            Some("provider_headers"),
        ),
        (
            Reply::PendingBody,
            "streaming",
            Some("provider_first_event"),
        ),
        (Reply::PendingAfterEvent, "streaming", None),
        (Reply::Complete, "completed", None),
        (Reply::Unauthorized, "failed", None),
    ] {
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter("ponta_studio=warn,ponta_studio::ai::diagnostics=info")
            .without_time()
            .with_ansi(false)
            .with_writer(move || Capture(writer.clone()))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let proxy = ProviderProxy::new(Arc::new(Gateway(reply)));
        let handle = proxy
            .open_run(
                ProbeSnapshot {
                    id: "private-provider-id".into(),
                    kind: ponta_studio::contracts::ProviderKind::AnthropicGateway,
                    model: "private-model".into(),
                    base_url: Some("https://private.gateway.example/private-route".into()),
                    auth_header: ponta_studio::contracts::AuthHeader::XApiKey,
                    secret: String::from("private-api-key").into(),
                },
                now_ms() + 10_000,
                CancellationToken::new(),
            )
            .unwrap();
        let capability = handle.capability.clone();
        let result = tokio::time::timeout(Duration::from_millis(25), async {
            let response = proxy.relay(&capability, RelayIncoming {
                headers: RelayHeaders::default(),
                body: br#"{"model":"private-model","stream":true,"messages":[{"role":"user","content":"private-prompt"}]}"#.to_vec(),
            }, CancellationToken::new()).await?;
            to_bytes(response.into_body(), 1024).await.map_err(|_| ProxyRelayError::AttemptDenied)
        }).await;
        match reply {
            Reply::Complete => assert!(result.unwrap().is_ok()),
            Reply::Unauthorized => assert!(result.unwrap().is_err()),
            _ => assert!(result.is_err()),
        }
        handle.close();
        assert!(
            String::from_utf8_lossy(&output.lock().unwrap()).contains("provider_attempt_finished")
        );
        drop(handle);
        let log = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert_eq!(log.matches("provider_attempt_finished").count(), 1);
        assert!(log.contains(&format!("stage=\"{expected}\"")), "{log}");
        for field in [
            "attempt_id=",
            "request=1",
            "elapsed_ms=",
            "provider_request_finished",
            "provider_attempt_finished",
            "provider_dispatch",
        ] {
            assert!(log.contains(field), "missing {field} in {log}");
        }
        if let Some(absent) = absent {
            assert!(!log.contains(absent), "{log}");
        }
        if matches!(reply, Reply::PendingAfterEvent | Reply::Complete) {
            assert!(log.contains("provider_first_event"), "{log}");
            assert!(log.contains("bytes_received=22"), "{log}");
        }
        if matches!(reply, Reply::Complete) {
            assert!(log.contains("completed=1"), "{log}");
        }
        if matches!(reply, Reply::Unauthorized) {
            assert!(log.contains("status=401"), "{log}");
        }
        for private in [
            capability.as_str(),
            "private-api-key",
            "private-prompt",
            "private-model",
            "private-provider-id",
            "private.gateway.example",
            "private-route",
        ] {
            assert!(!log.contains(private), "private data in diagnostics");
        }
    }
}
#[tokio::test(flavor = "current_thread")]
async fn agent_timeout_without_http_requests_is_correlated_to_the_run() {
    use ponta_studio::{
        ai::AiService,
        contracts::{parse_create_provider, AgentResult, AiRunState},
        projects::ProjectService,
        render::RenderLaunch,
    };
    use serde_json::json;
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("ponta_studio=warn,ponta_studio::ai::diagnostics=info")
        .without_time()
        .with_ansi(false)
        .with_writer(move || Capture(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let temp = tempfile::tempdir().unwrap();
    let (db, store) = common::open(temp.path());
    let projects = ProjectService::new(db.clone(), store.clone());
    let project = projects.create_project("Private project").unwrap();
    let proxy = Arc::new(ProviderProxy::new(Arc::new(Gateway(Reply::Complete))));
    let agent: AgentProbeFn = Arc::new(|_, _, _| {
        Box::pin(async {
            Ok(AgentResult::Failure {
                code: "TIMEOUT".into(),
            })
        })
    });
    let providers = Arc::new(ProviderService::new(
        db.clone(),
        SecretKey {
            key: [4; 32].into(),
            fallback: false,
        },
        Arc::new(RelayProbeRunner::new(proxy.clone(), agent.clone())),
    ));
    let provider = providers.create_provider(parse_create_provider(&json!({
        "kind":"claude_api","label":"Private label","model":"private-model","secret":"private-api-key"
    })).unwrap()).unwrap();
    db.with(|c| {
        c.execute("UPDATE providers SET verified_version=config_version", [])?;
        Ok(())
    })
    .unwrap();
    let ai = AiService::new(
        db,
        store,
        providers,
        proxy,
        agent,
        RenderLaunch::from_resources(temp.path()),
        Arc::new(common::Events),
    );
    let run = ai.start_ai_run(&project.id, &json!({
        "providerId":provider.id,"configVersion":1,"baseRevisionId":project.current_revision_id,"prompt":"private-prompt"
    }), "private-idempotency-key").unwrap();
    let done = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let view = ai.get_ai_run(&run.id).unwrap();
            if view.state == AiRunState::Failed {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done.error_code.as_deref(), Some("TIMEOUT"));
    let log = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    for field in [
        run.id.as_str(),
        "ai_run_started",
        "ai_agent_started",
        "ai_agent_returned",
        "ai_run_finished",
        "stage=Editing",
        "code=\"TIMEOUT\"",
        "started=0",
        "completed=0",
    ] {
        assert!(log.contains(field), "missing {field} in {log}");
    }
    assert!(!log.contains("provider_dispatch"));
    for private in [
        "private-prompt",
        "private-api-key",
        "private-model",
        "Private label",
        "private-idempotency-key",
    ] {
        assert!(!log.contains(private), "private data in diagnostics");
    }
}
