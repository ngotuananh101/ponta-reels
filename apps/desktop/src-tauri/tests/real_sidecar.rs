#![cfg(target_os = "linux")]
mod common;
use axum::{http::HeaderMap, routing::post, Json, Router};
use futures_util::{future::BoxFuture, StreamExt};
use ponta_studio::{
    ai::{relay_agent, AiService},
    contracts::{parse_create_provider, parse_update_provider, AiPhase, AiRunState},
    preview::{preview_response, PreviewDeps, PreviewRegistry, ORIGIN},
    projects::ProjectService,
    providers::*,
    render::RenderLaunch,
    sidecars::{resource_root, AgentLauncher},
};
use serde_json::{json, Value};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

// The production egress policy still resolves and pins a public address. Only this
// test transport connects to the fixture, never to a real provider.
struct LocalGateway(SocketAddr);
impl PinnedDialer for LocalGateway {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        assert_eq!((host, port), ("gateway.example.com", 443));
        Box::pin(async { Ok(vec![IpAddr::from([93, 184, 216, 34])]) })
    }
    fn dial(
        &self,
        r: DialRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<DialResponse, EgressError>> {
        Box::pin(async move {
            assert_eq!(r.path, "/v1/messages");
            let mut request = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap()
                .post(format!("http://{}{}", self.0, r.path));
            for (name, value) in r.headers {
                request = request.header(name, value);
            }
            let response = request.body(r.body).send().await.unwrap();
            Ok(DialResponse {
                status: response.status().as_u16(),
                content_type: response.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .to_owned(),
                body: Box::pin(
                    response
                        .bytes_stream()
                        .map(|b| b.map_err(|_| EgressError::Unreachable)),
                ),
            })
        })
    }
}
const MODEL: &str = "agentrouter/deepseek-v4.1-flash";
fn script(turn: usize, body: Value, edited: &str) -> String {
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["stream"], true);
    let tool = if turn < 2 {
        "mcp__studio__probe_echo"
    } else {
        "mcp__studio__write_source"
    };
    assert!(body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == tool));
    let messages = body["messages"].to_string();
    let (block, delta, reason) = match turn {
        0 | 2 => {
            let input = if turn == 0 {
                let challenge = &messages.split_once("challenge: ").unwrap().1[..32];
                json!({"challenge":challenge})
            } else {
                json!({"path":"index.html","content":edited})
            };
            (
                json!({"type":"tool_use","id":"toolu_fixture","name":tool,"input":{}}),
                json!({"type":"input_json_delta","partial_json":input.to_string()}),
                "tool_use",
            )
        }
        1 | 3 => {
            assert!(messages.contains("tool_result"));
            assert!(messages.contains(if turn == 1 {
                "Challenge accepted."
            } else {
                "Staged."
            }));
            (
                json!({"type":"text","text":""}),
                json!({"type":"text_delta","text":"Done."}),
                "end_turn",
            )
        }
        _ => panic!("Unexpected SDK turn"),
    };
    let events = [
        json!({"type":"message_start", "message": {
            "id": format!("msg_{turn}"), "type":"message", "role":"assistant", "content":[],
            "model":MODEL, "stop_reason":null, "stop_sequence":null,
            "usage":{"input_tokens":14,"output_tokens":0}
        }}),
        json!({"type":"content_block_start", "index":0, "content_block":block}),
        json!({"type":"content_block_delta", "index":0, "delta":delta}),
        json!({"type":"content_block_stop", "index":0}),
        json!({"type":"message_delta", "delta":{"stop_reason":reason,"stop_sequence":null},
            "usage":{"output_tokens":8}}),
        json!({"type":"message_stop"}),
    ];
    events
        .iter()
        .map(|v| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap()))
        .collect()
}
#[tokio::test]
async fn bundled_sdk_probes_then_proposes_and_applies_an_edit() {
    if std::env::var("PONTA_REAL_SIDECAR").as_deref() != Ok("1") {
        return;
    }
    exercise_edit(Duration::ZERO).await;
}

#[tokio::test]
#[ignore = "requires bundled desktop resources and over two minutes of wall time"]
async fn bundled_sdk_completes_edit_after_two_minutes_without_headers() {
    exercise_edit(Duration::from_secs(125)).await;
}

async fn exercise_edit(edit_delay: Duration) {
    let tmp = tempfile::tempdir().unwrap();
    let root = resource_root();
    let (db, store) = common::open(tmp.path());
    let projects =
        ProjectService::new(db.clone(), store.clone()).with_template_dir(root.join("template"));
    let p = projects.create_project("SDK").unwrap();
    let before = projects
        .get_revision(&p.id, &p.current_revision_id)
        .unwrap();
    let edited = before.files["index.html"].replace("M0 Fixture", "Edited title");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = Arc::new(ProviderProxy::new(Arc::new(LocalGateway(
        listener.local_addr().unwrap(),
    ))));
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let replacement = edited.clone();
    let app = Router::new().route(
        "/v1/messages",
        post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                if headers["x-api-key"] == "wrong" {
                    return (
                        http::StatusCode::UNAUTHORIZED,
                        [("content-type", "application/json")],
                        "{}".into(),
                    );
                }
                assert_eq!(headers["x-api-key"], "fixture-key");
                assert!(!headers.contains_key("authorization"));
                let turn = count.fetch_add(1, Ordering::SeqCst);
                if turn == 2 {
                    tokio::time::sleep(edit_delay).await;
                }
                (
                    http::StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    script(turn, body, &replacement),
                )
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let agent = relay_agent(
        proxy.clone(),
        Arc::new(AgentLauncher::from_resources(&root)),
    );
    let providers = Arc::new(ProviderService::new(
        db.clone(),
        SecretKey {
            key: [7; 32].into(),
            fallback: false,
        },
        Arc::new(RelayProbeRunner::new(proxy.clone(), agent.clone())),
    ));
    let input = json!({
        "kind":"anthropic_gateway", "label":"Mock", "baseUrl":"https://gateway.example.com",
        "authHeader":"x-api-key", "model": MODEL, "secret":"wrong"
    });
    let provider = providers
        .create_provider(parse_create_provider(&input).unwrap())
        .unwrap();
    let failure = providers.test_provider(&provider.id).await.unwrap();
    assert_eq!(probe_message_json(&failure)["code"], "AUTH_FAILED");
    assert_eq!(probe_message_json(&failure)["upstream"]["status"], 401);
    let patch = parse_update_provider(&json!({"secret":"fixture-key"})).unwrap();
    let provider = providers.update_provider(&provider.id, patch).unwrap();
    let status = providers.test_provider(&provider.id).await.unwrap();
    assert_eq!(
        probe_message_json(&status),
        json!({"verified":true,"code":"VERIFIED"}),
        "{} requests",
        calls.load(Ordering::SeqCst)
    );
    let preview = PreviewDeps::load(db.clone(), store.clone(), &root).unwrap();
    let ai = AiService::new(
        db,
        store,
        providers,
        proxy,
        agent,
        RenderLaunch::from_resources(&root),
        Arc::new(common::Events),
    );
    let prompt = "  Sửa tiêu đề  ";
    let edit = json!({
        "providerId": provider.id, "configVersion": provider.config_version,
        "baseRevisionId": before.id, "prompt": prompt
    });
    let run = ai.start_ai_run(&p.id, &edit, "edit").unwrap();
    let done = tokio::time::timeout(edit_delay + Duration::from_secs(90), async {
        loop {
            let j = ai.get_ai_run(&run.id).unwrap();
            if j.phase == AiPhase::Done {
                break j;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    server.abort();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(done.state, AiRunState::Succeeded, "{:?}", done.error_code);
    assert_eq!(done.prompt, prompt);
    assert_eq!(
        projects.get_project(&p.id).unwrap().current_revision_id,
        before.id
    );
    let candidate = done.candidate_id.unwrap();
    let registry = PreviewRegistry::default();
    let token = registry.issue_candidate(&p.id, &run.id, &candidate);
    let request = http::Request::builder()
        .uri(format!(
            "{ORIGIN}/candidate-preview/{token}/content/index.html"
        ))
        .body(Vec::new())
        .unwrap();
    let read = || preview_response(&registry, &request, &preview);
    assert!(String::from_utf8_lossy(read().body()).contains("Edited title"));
    let revision = ai.apply_ai_candidate(&run.id, &candidate).unwrap();
    assert_eq!(read().status(), 404);
    assert_ne!(revision, before.id);
    assert_eq!(
        projects.get_revision(&p.id, &revision).unwrap().files["index.html"],
        edited
    );
    assert_eq!(ai.get_ai_run(&run.id).unwrap().prompt, prompt);
}
