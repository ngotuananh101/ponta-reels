mod common;
use ponta_studio::{
    ai::AiService,
    contracts::{parse_create_provider, AgentResult, AiRunState, AiRunView},
    projects::ProjectService,
    providers::*,
    render::RenderLaunch,
};
use serde_json::json;
use std::{path::Path, sync::Arc, time::Duration};

fn open(path: &Path, agent: AgentProbeFn) -> (AiService, ProjectService, String) {
    let (db, store) = common::open(path);
    let proxy = Arc::new(ProviderProxy::new(Arc::new(ReqwestDialer)));
    let providers = Arc::new(ProviderService::new(
        db.clone(),
        SecretKey {
            key: [9; 32].into(),
            fallback: false,
        },
        Arc::new(RelayProbeRunner::new(proxy.clone(), agent.clone())),
    ));
    let id = if let Some(p) = providers.list_choices().unwrap().first() {
        p.id.clone()
    } else {
        let input = json!({"kind":"claude_api","label":"Stub","model":"m","secret":"fixture"});
        let p = providers
            .create_provider(parse_create_provider(&input).unwrap())
            .unwrap();
        db.with(|c| {
            c.execute(
                "UPDATE providers SET verified_version=config_version WHERE id=?",
                [&p.id],
            )?;
            Ok(())
        })
        .unwrap();
        p.id
    };
    let projects = ProjectService::new(db.clone(), store.clone());
    (
        AiService::new(
            db,
            store,
            providers,
            proxy,
            agent,
            RenderLaunch::from_resources(path),
            Arc::new(common::Events),
        ),
        projects,
        id,
    )
}
async fn wait(ai: &AiService, id: &str, state: AiRunState) -> AiRunView {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let run = ai.get_ai_run(id).unwrap();
            if run.state == state {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[test]
fn queued_restart_failure_and_cancellation_keep_prompt_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let prompt = format!(" {} ", "界".repeat(2730));
    assert_eq!(prompt.len(), 8192);
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    // Drop a single-thread runtime before its spawned worker can claim the queued job.
    let (project, input, id) = runtime().block_on(async {
        let (ai, projects, provider) =
            open(tmp.path(), Arc::new(|_, _, _| panic!("premature launch")));
        let p = projects.create_project("Queued").unwrap();
        let input = json!({
            "providerId": provider, "configVersion": 1,
            "baseRevisionId": p.current_revision_id, "prompt": prompt
        });
        let run = ai.start_ai_run(&p.id, &input, "original").unwrap();
        assert_eq!(run.state, AiRunState::Queued);
        (p, input, run.id)
    });
    runtime().block_on(async {
        let first = std::sync::atomic::AtomicBool::new(true);
        let (ai, _, _) = open(
            tmp.path(),
            Arc::new(move |_, _, _| {
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    Box::pin(async {
                        Ok(AgentResult::Failure {
                            code: "TIMEOUT".into(),
                        })
                    })
                } else {
                    Box::pin(std::future::pending())
                }
            }),
        );
        ai.resume_queued().unwrap();
        let failed = wait(&ai, &id, AiRunState::Failed).await;
        assert_eq!(failed.error_code.as_deref(), Some("TIMEOUT"));
        assert_eq!(failed.prompt.as_bytes(), prompt.as_bytes());
        let run = ai.start_ai_run(&project.id, &input, "retry").unwrap();
        wait(&ai, &run.id, AiRunState::Running).await;
        assert_eq!(
            ai.start_ai_run(&project.id, &input, "other")
                .err()
                .unwrap()
                .code,
            "AI_BUSY"
        );
        ai.cancel_ai_run(&run.id).unwrap();
        let cancelled = wait(&ai, &run.id, AiRunState::Cancelled).await;
        assert_eq!(cancelled.prompt.as_bytes(), prompt.as_bytes());
        assert!(!ai.active_work().unwrap());
    });
}
