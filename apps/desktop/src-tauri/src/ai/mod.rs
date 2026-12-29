pub(crate) mod candidates;
mod edit;
mod runs;
#[cfg(test)]
mod tests;
use crate::{
    contracts::{
        self, AgentResult, AgentTask, AiRunState, AiRunView, AiUsage, Manifest, SourceChange,
        AI_RUN_TIMEOUT_MS,
    },
    db::{new_id, now_ms, Db},
    events::EventSink,
    projects,
    providers::{AgentProbeFn, ProviderProxy, ProviderService, RelayServer},
    render::{validate_candidate, RenderLaunch},
    sidecars::AgentLauncher,
    storage::BlobStore,
    AppError, AppResult,
};
pub use candidates::CandidateView;
use candidates::Proposal;
pub use edit::relay_agent;
use runs::get;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Worker {
    closed: AtomicBool,
    slot: tokio::sync::Mutex<()>,
    active: Mutex<Option<(String, CancellationToken)>>,
}
#[derive(Clone)]
pub struct AiService {
    db: Db,
    store: BlobStore,
    providers: Arc<ProviderService>,
    proxy: Arc<ProviderProxy>,
    agent: AgentProbeFn,
    launch: Arc<RenderLaunch>,
    events: Arc<dyn EventSink>,
    worker: Arc<Worker>,
}
fn error(code: &str) -> AppError {
    AppError::new(code, "Cannot complete AI request")
}
fn invalid() -> AppError {
    error("INVALID_CANDIDATE")
}
impl AiService {
    pub fn new(
        db: Db,
        store: BlobStore,
        providers: Arc<ProviderService>,
        proxy: Arc<ProviderProxy>,
        agent: AgentProbeFn,
        launch: RenderLaunch,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            db,
            store,
            providers,
            proxy,
            agent,
            launch: Arc::new(launch),
            events,
            worker: Arc::default(),
        }
    }
    fn emit(&self, job: &AiRunView) {
        self.events.emit("ai-run-updated", json!(job));
    }
}
