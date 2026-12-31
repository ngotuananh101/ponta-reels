use super::edit::classify;
use super::*;
use crate::{
    db::open_db,
    projects::{Project, ProjectService},
    providers::*,
};
use serde_json::json;
use std::{sync::Mutex, time::Duration};
struct Events(Mutex<Vec<Value>>);
impl EventSink for Events {
    fn emit(&self, event: &str, v: Value) {
        assert_eq!(event, "ai-run-updated");
        self.0.lock().unwrap().push(v);
    }
}
struct Fixture {
    _tmp: tempfile::TempDir,
    s: AiService,
    project: Project,
    projects: ProjectService,
    input: Value,
    events: Arc<Events>,
}
fn fixture(agent: AgentProbeFn) -> Fixture {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let db = Db::new(open_db(&dir.join("db")).unwrap());
    let store = BlobStore::new(dir.join("blobs")).unwrap();
    let projects = ProjectService::new(db.clone(), store.clone());
    let project = projects.create_project("AI").unwrap();
    let proxy = Arc::new(ProviderProxy::new(Arc::new(ReqwestDialer)));
    let providers = Arc::new(ProviderService::new(
        db.clone(),
        SecretKey {
            key: [4; 32].into(),
            fallback: false,
        },
        Arc::new(RelayProbeRunner::new(proxy.clone(), agent.clone())),
    ));
    let provider = providers
        .create_provider(
            crate::contracts::parse_create_provider(
                &json!({"kind":"claude_api","label":"Test","model":"test","secret":"dummy"}),
            )
            .unwrap(),
        )
        .unwrap();
    db.with(|c| {
        c.execute("UPDATE providers SET verified_version=config_version", [])?;
        Ok(())
    })
    .unwrap();
    let input = json!({"providerId":provider.id,"configVersion":1,"baseRevisionId":project.current_revision_id,"prompt":format!(" {} ","界".repeat(2730))});
    let mut launch = RenderLaunch::from_resources(dir);
    launch.node = "/bin/sh".into();
    launch.hyperframes_cli = dir.join("check.sh");
    std::fs::write(&launch.hyperframes_cli, "test -f assets/tone.wav && /usr/bin/grep -q 'test style' styles.css && echo '{\"ok\":true,\"browserSkipped\":false}'").unwrap();
    let events = Arc::new(Events(Mutex::default()));
    let s = AiService::new(db, store, providers, proxy, agent, launch, events.clone());
    Fixture {
        _tmp: t,
        s,
        project,
        projects,
        input,
        events,
    }
}
impl Fixture {
    fn start(&self, key: &str) -> AiRunView {
        self.s
            .start_ai_run(&self.project.id, &self.input, key)
            .unwrap()
    }
    async fn until(&self, id: &str, state: AiRunState) -> AiRunView {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let j = self.s.get_ai_run(id).unwrap();
                if j.state == state {
                    return j;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }
}
fn edit() -> AgentResult {
    AgentResult::Success {
        delta: Some([("styles.css".into(), Some("/* test style */".into()))].into()),
        usage: None,
    }
}
#[tokio::test]
async fn long_edit_stays_running_until_cancelled() {
    let f = fixture(Arc::new(|_, _, _| Box::pin(std::future::pending())));
    let run = f.start("long-edit");
    f.until(&run.id, AiRunState::Running).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3600)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert_eq!(f.s.get_ai_run(&run.id).unwrap().state, AiRunState::Running);
    let deadline: Option<i64> =
        f.s.db
            .with(|c| {
                Ok(c.query_row(
                    "SELECT deadline_at FROM ai_runs WHERE id=?",
                    [&run.id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
    assert_eq!(deadline, None);
    f.s.cancel_ai_run(&run.id).unwrap();
    f.until(&run.id, AiRunState::Cancelled).await;
}
#[tokio::test]
async fn cancellation_idempotency_busy_and_history() {
    let f = fixture(Arc::new(|_, _, _| Box::pin(std::future::pending())));
    let j = f.start("one");
    assert_eq!(f.start("one").id, j.id);
    let mut input = f.input.clone();
    input["prompt"] = json!("different");
    assert_eq!(
        f.s.start_ai_run(&f.project.id, &input, "one")
            .err()
            .unwrap()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    let b = f.projects.create_project("B").unwrap();
    input["baseRevisionId"] = json!(b.current_revision_id);
    assert_eq!(
        f.s.start_ai_run(&b.id, &input, "two").err().unwrap().code,
        "AI_BUSY"
    );
    f.until(&j.id, AiRunState::Running).await;
    assert_eq!(
        f.s.cancel_ai_run(&j.id).unwrap().state,
        AiRunState::Cancelling
    );
    let x = f.until(&j.id, AiRunState::Cancelled).await;
    assert_eq!(x.prompt.len(), 8192);
    assert_eq!(x.prompt, f.input["prompt"]);
    assert_eq!(x.error_code.unwrap(), "CANCELLED");
    assert_eq!(
        f.events.0.lock().unwrap().last().unwrap()["state"],
        "cancelled"
    );
    let y = f.start("three");
    f.s.shutdown_now().await.unwrap();
    assert_eq!(
        f.s.get_ai_run(&y.id).unwrap().error_code.unwrap(),
        "CANCELLED_BY_QUIT"
    );
    assert_eq!(
        f.s.list_ai_runs(&f.project.id, Some(&y.id)).unwrap()[0].id,
        j.id
    );
}
#[tokio::test]
async fn failures_retain_raw_prompt() {
    for (response, code) in [
        (
            AgentResult::Failure {
                code: "TIMEOUT".into(),
            },
            "TIMEOUT",
        ),
        (
            AgentResult::Success {
                delta: None,
                usage: None,
            },
            "AGENT_NO_RESPONSE",
        ),
        (
            AgentResult::Success {
                delta: Some([("index.html".into(), None)].into()),
                usage: None,
            },
            "INVALID_CANDIDATE",
        ),
    ] {
        let f = fixture(Arc::new(move |_, _, _| {
            let r = response.clone();
            Box::pin(async move { Ok(r) })
        }));
        let j = f.start("run");
        let r = f.until(&j.id, AiRunState::Failed).await;
        assert_eq!(r.prompt, f.input["prompt"]);
        assert_eq!(r.error_code.as_deref(), Some(code));
    }
}
#[cfg(unix)]
#[tokio::test]
async fn apply_is_explicit_atomic_and_idempotent() {
    let f = fixture(Arc::new(|_, _, _| Box::pin(async { Ok(edit()) })));
    let j = f.start("one");
    let y = f.until(&j.id, AiRunState::Succeeded).await;
    let cid = y.candidate_id.unwrap();
    assert_eq!(f.projects.list_revisions(&f.project.id).unwrap().len(), 1);
    let v = f.s.get_ai_candidate(&j.id, &cid).unwrap();
    assert_eq!(v.changes[0].path, "styles.css");
    let id = f.s.apply_ai_candidate(&j.id, &cid).unwrap();
    assert_eq!(id, f.s.apply_ai_candidate(&j.id, &cid).unwrap());
    let r = f.projects.get_revision(&f.project.id, &id).unwrap();
    assert_eq!(r.source, "ai");
    assert_eq!(r.files["styles.css"], "/* test style */");
    assert_eq!(f.projects.list_revisions(&f.project.id).unwrap().len(), 2);
}
#[cfg(unix)]
#[tokio::test]
async fn stale_apply_is_rejected() {
    let f = fixture(Arc::new(|_, _, _| Box::pin(async { Ok(edit()) })));
    let j = f.start("one");
    let y = f.until(&j.id, AiRunState::Succeeded).await;
    f.projects
        .restore_revision(&f.project.id, &j.base_revision_id, &j.base_revision_id)
        .unwrap();
    assert_eq!(
        f.s.apply_ai_candidate(&j.id, &y.candidate_id.unwrap())
            .unwrap_err()
            .code,
        "STALE_REVISION"
    );
}
#[tokio::test]
async fn changed_provider_is_fenced() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let g = gate.clone();
    let f = fixture(Arc::new(move |_, _, _| {
        let g = g.clone();
        Box::pin(async move {
            g.notified().await;
            Ok(edit())
        })
    }));
    let j = f.start("run");
    f.until(&j.id, AiRunState::Running).await;
    f.s.providers
        .update_provider(
            &j.provider.id,
            crate::contracts::ProviderPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    gate.notify_one();
    let y = f.until(&j.id, AiRunState::Failed).await;
    assert_eq!(y.error_code.as_deref(), Some("PROVIDER_CHANGED"));
    assert!(y.candidate_id.is_none());
}
#[test]
fn error_priority() {
    assert_eq!(
        classify("AGENT_FAILED", Some("PROVIDER_HTTP_403".into()), 0),
        "PROVIDER_HTTP_403"
    );
    assert_eq!(classify("AGENT_FAILED", None, 2), "AGENT_AFTER_RESPONSE");
}
