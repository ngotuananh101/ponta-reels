use super::*;
// Probe and edit use the same transport. The relay only knows the capability
// for this launch and is stopped when the future is dropped or returns.
pub fn relay_agent(proxy: Arc<ProviderProxy>, launcher: Arc<AgentLauncher>) -> AgentProbeFn {
    Arc::new(move |task, cap, signal| {
        let proxy = proxy.clone();
        let launcher = launcher.clone();
        Box::pin(async move {
            let child = signal.child_token();
            let key = cap.clone();
            let relay = RelayServer::start(
                cap.clone(),
                Arc::new(move |incoming, caller| {
                    let proxy = proxy.clone();
                    let key = key.clone();
                    Box::pin(async move { proxy.relay(&key, incoming, caller).await })
                }),
                child.clone(),
            )
            .await
            .map_err(|_| error("AGENT_LAUNCH_FAILED"))?;
            let result = launcher
                .run_agent(&task, &relay.url, &cap, child.clone())
                .await;
            child.cancel();
            let _ = relay.wait().await;
            result
        })
    })
}
pub(super) fn classify(code: &str, proxy: Option<String>, completed: u32) -> String {
    match code {
        "AGENT_FAILED" | "AGENT_NO_RESPONSE" => proxy.unwrap_or_else(|| {
            if completed == 0 {
                "AGENT_NO_RESPONSE"
            } else {
                "AGENT_AFTER_RESPONSE"
            }
            .into()
        }),
        _ => code.into(),
    }
}
impl AiService {
    pub(super) async fn edit(
        &self,
        run: &AiRunView,
        project: &str,
        deadline: i64,
        signal: CancellationToken,
    ) -> AppResult<(Proposal, Option<AiUsage>)> {
        let base = self
            .db
            .with(|c| Ok(projects::revision(c, project, &run.base_revision_id)?.1))?;
        let sources = contracts::read_editable_sources(&base, &self.store)
            .map_err(|_| error("PROJECT_UNAVAILABLE"))?;
        let providers = self.providers.clone();
        let choice = run.provider.clone();
        let snapshot = providers.edit_snapshot(&choice)?;
        let handle = self
            .proxy
            .open_run(snapshot, deadline, signal.clone())
            .map_err(|_| error("ATTEMPT_LOST"))?;
        handle.set_reauthorize(Arc::new(move || providers.edit_snapshot(&choice).ok()));
        tracing::info!(target: "ponta_studio::ai::diagnostics",
            run_id = %run.id, attempt_id = handle.diagnostic_id(), "ai_agent_started");
        let task = AgentTask::Edit {
            model: run.provider.model.clone(),
            deadline_ms: deadline,
            prompt: run.prompt.clone(),
            sources: sources.clone(),
        };
        let result = (self.agent)(task, handle.capability.clone(), signal.clone()).await;
        tracing::info!(target: "ponta_studio::ai::diagnostics",
            run_id = %run.id, attempt_id = handle.diagnostic_id(), "ai_agent_returned");
        handle.close();
        let failed = |code: &str| error(&classify(code, handle.edit_failure(), handle.completed()));
        let (delta, usage) = match result {
            Ok(AgentResult::Success {
                delta: Some(d),
                usage,
            }) if !d.is_empty() => (d, usage),
            Ok(AgentResult::Success { .. }) => return Err(failed("AGENT_FAILED")),
            Ok(AgentResult::Failure { code }) => return Err(failed(&code)),
            Err(e) => return Err(failed(&e.code)),
        };
        let proposal = Proposal::build(&base, sources, &delta)?;
        let validating = self.db.with(|c| {
            if c.execute("UPDATE ai_runs SET phase='validating',sequence=sequence+1 WHERE id=? AND state='running'", [&run.id])? != 1 {
                return Err(error("CANCELLED"));
            }
            get(c, &run.id)
        })?;
        self.emit(&validating);
        tracing::info!(target: "ponta_studio::ai::diagnostics",
            run_id = %run.id, "ai_validation_started");
        let tmp = tempfile::tempdir_in(&self.launch.cache_dir).map_err(|_| invalid())?;
        let dir = tmp.path().join("input");
        proposal.stage(&self.store, &dir)?;
        validate_candidate(&self.launch, &dir, signal)
            .await
            .map_err(|_| invalid())?;
        Ok((proposal, usage))
    }
}
