use super::*;
use rusqlite::Row;
fn row(r: &Row<'_>) -> rusqlite::Result<AiRunView> {
    let decode = |name: &str| -> rusqlite::Result<Value> {
        r.get::<_, Option<String>>(name)?
            .map_or(Ok(Value::Null), |v| {
                serde_json::from_str(&v).map_err(|_| rusqlite::Error::InvalidQuery)
            })
    };
    serde_json::from_value(json!({
        "id": r.get::<_,String>("id")?,
        "baseRevisionId": r.get::<_,String>("base_revision_id")?,
        "provider": decode("provider_snapshot")?,
        "prompt": r.get::<_,String>("prompt")?,
        "state": r.get::<_,String>("state")?,
        "phase": r.get::<_,String>("phase")?,
        "sequence": r.get::<_,i64>("sequence")?,
        "errorCode": r.get::<_,Option<String>>("error_code")?,
        "candidateId": r.get::<_,Option<String>>("candidate_id")?,
        "appliedRevisionId": r.get::<_,Option<String>>("applied_revision_id")?,
        "usage": decode("usage")?
    }))
    .map_err(|_| rusqlite::Error::InvalidQuery)
}
pub(super) fn get(c: &Connection, id: &str) -> AppResult<AiRunView> {
    c.query_row("SELECT * FROM ai_runs WHERE id=?", [id], row)
        .optional()?
        .ok_or_else(|| error("NOT_FOUND"))
}
fn active(c: &Connection, project: Option<&str>) -> AppResult<Option<String>> {
    Ok(c.query_row("SELECT id FROM ai_runs WHERE (?1 IS NULL OR project_id=?1) AND state IN ('queued','running','cancelling')", [project], |r| r.get(0)).optional()?)
}
impl AiService {
    pub fn get_ai_run(&self, id: &str) -> AppResult<AiRunView> {
        self.db.with(|c| get(c, id))
    }
    pub fn list_ai_runs(&self, project: &str, before: Option<&str>) -> AppResult<Vec<AiRunView>> {
        self.db.with(|c| {
            let mut q = c.prepare("SELECT * FROM ai_runs WHERE project_id=?1 AND (?2 IS NULL OR (created_at,id)<(SELECT created_at,id FROM ai_runs WHERE id=?2 AND project_id=?1)) ORDER BY created_at DESC,id DESC LIMIT 100")?;
            let rows = q.query_map(params![project, before], row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
    pub fn start_ai_run(&self, project: &str, input: &Value, key: &str) -> AppResult<AiRunView> {
        let input = contracts::parse_ai_run_input(input)?;
        contracts::validate_idempotency_key(key)?;
        let hash = contracts::sha256_hex(
            json!([
                project,
                input.base_revision_id,
                input.provider_id,
                input.config_version,
                input.prompt
            ])
            .to_string()
            .as_bytes(),
        );
        let (job, created) = self.db.with(|c| {
            if self.worker.closed.load(Ordering::Acquire) {
                return Err(error("SHUTTING_DOWN"));
            }
            let old = c.query_row("SELECT id,request_hash FROM ai_runs WHERE idempotency_key=?", [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()?;
            if let Some((id, h)) = old {
                if h != hash {
                    return Err(error("IDEMPOTENCY_CONFLICT"));
                }
                return Ok((get(c, &id)?, false));
            }
            projects::check_base(c, project, &input.base_revision_id)?;
            projects::revision(c, project, &input.base_revision_id)?;
            let choice = ProviderService::edit_choice(c, &input.provider_id, input.config_version)?;
            if active(c, None)?.is_some() {
                return Err(error("AI_BUSY"));
            }
            let id = new_id();
            c.execute(
                "INSERT INTO ai_runs (id,project_id,base_revision_id,provider_id,provider_version,provider_snapshot,prompt,idempotency_key,request_hash,created_at)
 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,max(?10,coalesce((SELECT max(created_at)+1 FROM ai_runs WHERE project_id=?2),0)))",
                params![id, project, input.base_revision_id, input.provider_id, input.config_version, json!(choice).to_string(), input.prompt, key, hash, now_ms()],
            )?;
            Ok((get(c, &id)?, true))
        })?;
        if created {
            self.emit(&job);
            self.resume_queued()?;
        }
        Ok(job)
    }
    pub fn resume_queued(&self) -> AppResult<()> {
        let s = self.clone();
        tokio::spawn(async move {
            let _slot = s.worker.slot.lock().await;
            if s.process_next().await.is_err() {
                tracing::error!("AI run persistence failed");
            }
        });
        Ok(())
    }
    async fn process_next(&self) -> AppResult<()> {
        let signal = CancellationToken::new();
        let deadline = now_ms() + AI_RUN_TIMEOUT_MS;
        let claimed = self.db.with(|c| {
            if self.worker.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            let Some((id, project)) = c.query_row("SELECT id,project_id FROM ai_runs WHERE state='queued'", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? else { return Ok(None) };
            c.execute("UPDATE ai_runs SET state='running',phase='editing',sequence=sequence+1,started_at=?,deadline_at=? WHERE id=?", params![now_ms(), deadline, id])?;
            let run = get(c, &id)?;
            *self.worker.active.lock().unwrap() = Some((id, signal.clone()));
            Ok(Some((run, project)))
        })?;
        let Some((run, project)) = claimed else {
            return Ok(());
        };
        tracing::info!(target: "ponta_studio::ai::diagnostics",
            run_id = %run.id, timeout_ms = AI_RUN_TIMEOUT_MS, "ai_run_started");
        self.emit(&run);
        let result = tokio::select! {
        biased;
        _ = signal.cancelled()=>Err(error("CANCELLED")),
        outcome=tokio::time::timeout(Duration::from_millis(AI_RUN_TIMEOUT_MS as u64),self.edit(&run,&project,deadline,signal.clone()))=>outcome.unwrap_or_else(|_|Err(error("TIMEOUT"))),
        };
        signal.cancel();
        let result = self.finish(&run, deadline, result);
        *self.worker.active.lock().unwrap() = None;
        self.emit(&result?);
        Ok(())
    }
    fn finish(
        &self,
        run: &AiRunView,
        deadline: i64,
        result: AppResult<(Proposal, Option<AiUsage>)>,
    ) -> AppResult<AiRunView> {
        self.db.with(|c| {
            let tx = c.transaction()?;
            let id = &run.id;
            let current = get(&tx, id)?;
            let now = now_ms();
            let result = if current.state == AiRunState::Cancelling {
                Err(error(current.error_code.as_deref().unwrap_or("CANCELLED")))
            } else if current.state != AiRunState::Running {
                return Ok(current);
            } else if now >= deadline {
                Err(error("TIMEOUT"))
            } else if ProviderService::edit_choice(&tx, &run.provider.id, run.provider.config_version).is_err() {
                Err(error("PROVIDER_CHANGED"))
            } else {
                result
            };
            tracing::info!(target: "ponta_studio::ai::diagnostics",
                run_id = %run.id, stage = ?current.phase,
                elapsed_ms = now.saturating_sub(deadline.saturating_sub(AI_RUN_TIMEOUT_MS)),
                code = result.as_ref().err().map(|e| e.code.as_str()).unwrap_or("OK"),
                "ai_run_finished");
            match result {
                Ok((proposal, usage)) => {
                    let cid = new_id();
                    tx.execute("INSERT INTO ai_candidates(id,run_id,manifest,changes,created_at) VALUES (?,?,?,?,?)", params![cid, id, json!(proposal.manifest).to_string(), json!(proposal.changes).to_string(), now])?;
                    tx.execute("UPDATE ai_runs SET state='succeeded',phase='done',sequence=sequence+1,candidate_id=?,usage=?,finished_at=? WHERE id=?", params![cid, usage.map(|u| json!(u).to_string()), now, id])?;
                }
                Err(e) => {
                    let state = if current.state == AiRunState::Cancelling { "cancelled" } else { "failed" };
                    tx.execute("UPDATE ai_runs SET state=?,phase='done',sequence=sequence+1,error_code=?,finished_at=? WHERE id=?", params![state, e.code, now, id])?;
                }
            }
            let view = get(&tx, id)?;
            tx.commit()?;
            Ok(view)
        })
    }
    fn cancel(&self, id: &str, code: &str) -> AppResult<AiRunView> {
        let run = self.db.with(|c| {
            c.execute("UPDATE ai_runs SET state=CASE WHEN state='queued' THEN 'cancelled' ELSE 'cancelling' END,phase=CASE WHEN state='queued' THEN 'done' ELSE phase END,sequence=sequence+1,error_code=?1,finished_at=CASE WHEN state='queued' THEN ?2 END WHERE id=?3 AND state IN ('queued','running','cancelling')", params![code, now_ms(), id])?;
            if let Some((active, token)) = self.worker.active.lock().unwrap().as_ref() {
                if active == id {
                    token.cancel();
                }
            }
            get(c, id)
        })?;
        self.emit(&run);
        Ok(run)
    }
    pub fn cancel_ai_run(&self, id: &str) -> AppResult<AiRunView> {
        self.cancel(id, "CANCELLED")
    }
    pub fn active_work(&self) -> AppResult<bool> {
        self.db.with(|c| Ok(active(c, None)?.is_some()))
    }
    async fn drain(&self, project: Option<&str>, code: &str) -> AppResult<()> {
        if let Some(id) = self.db.with(|c| active(c, project))? {
            self.cancel(&id, code)?;
            let _slot = self.worker.slot.lock().await;
        }
        Ok(())
    }
    pub async fn cancel_project(&self, project: &str) -> AppResult<()> {
        self.drain(Some(project), "CANCELLED").await
    }
    pub async fn shutdown_now(&self) -> AppResult<()> {
        self.worker.closed.store(true, Ordering::Release);
        self.drain(None, "CANCELLED_BY_QUIT").await
    }
}
