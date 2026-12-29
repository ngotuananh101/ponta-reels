use super::*;
use std::{fs, path::Path};
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateView {
    pub id: String,
    pub changes: Vec<SourceChange>,
    pub expires_at: Option<i64>,
}
// Proposed texts live only in the delta until apply. This avoids both GC races
// and orphan blobs when a review is abandoned.
pub(crate) struct Proposal {
    pub manifest: Manifest,
    pub changes: Vec<SourceChange>,
    pub sources: BTreeMap<String, String>,
}
impl Proposal {
    pub(super) fn build(
        base: &Manifest,
        mut sources: BTreeMap<String, String>,
        delta: &BTreeMap<String, Option<String>>,
    ) -> AppResult<Self> {
        let built = contracts::build_ai_candidate(base, &sources, delta).map_err(|_| invalid())?;
        if built.changes.is_empty() {
            return Err(invalid());
        }
        for change in &built.changes {
            if let Some(text) = &change.after {
                sources.insert(change.path.clone(), text.clone());
            } else {
                sources.remove(&change.path);
            }
        }
        Ok(Self {
            manifest: built.manifest,
            changes: built.changes,
            sources,
        })
    }
    pub(super) fn stage(&self, store: &BlobStore, dir: &Path) -> AppResult<()> {
        let fixed: Vec<_> = self
            .manifest
            .files
            .iter()
            .filter(|f| !self.sources.contains_key(&f.path))
            .cloned()
            .collect();
        if fixed.is_empty() {
            fs::create_dir(dir).map_err(|_| invalid())?;
        } else {
            store.materialize(
                &contracts::create_manifest(fixed).map_err(|_| invalid())?,
                dir,
            )?;
        }
        for (name, text) in &self.sources {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().ok_or_else(invalid)?).map_err(|_| invalid())?;
            fs::write(path, text).map_err(|_| invalid())?;
        }
        Ok(())
    }
}
pub(crate) fn load_proposal(
    c: &Connection,
    store: &BlobStore,
    project: &str,
    run: &str,
    cid: &str,
) -> AppResult<Proposal> {
    let (rev, manifest, changes): (String, String, String) = c.query_row("SELECT r.base_revision_id,a.manifest,a.changes FROM ai_runs r JOIN ai_candidates a ON a.run_id=r.id AND a.id=r.candidate_id WHERE r.project_id=? AND r.id=? AND a.id=? AND r.state='succeeded'", params![project, run, cid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?.ok_or_else(|| error("NOT_FOUND"))?;
    let (_, base) = projects::revision(c, project, &rev)?;
    let sources = contracts::read_editable_sources(&base, store)?;
    let changes: Vec<SourceChange> = serde_json::from_str(&changes).map_err(|_| invalid())?;
    let delta = changes
        .iter()
        .map(|ch| (ch.path.clone(), ch.after.clone()))
        .collect();
    let proposal = Proposal::build(&base, sources, &delta)?;
    if proposal.changes != changes
        || proposal.manifest
            != serde_json::from_str::<Manifest>(&manifest).map_err(|_| invalid())?
    {
        return Err(invalid());
    }
    Ok(proposal)
}
fn project_id(c: &Connection, id: &str) -> AppResult<String> {
    c.query_row("SELECT project_id FROM ai_runs WHERE id=?", [id], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| error("NOT_FOUND"))
}
impl AiService {
    pub fn get_ai_candidate(&self, run: &str, cid: &str) -> AppResult<CandidateView> {
        self.db.with(|c| {
            let project = project_id(c, run)?;
            let proposal = load_proposal(c, &self.store, &project, run, cid)?;
            Ok(CandidateView {
                id: cid.into(),
                changes: proposal.changes,
                expires_at: None,
            })
        })
    }
    pub fn preview_grant_for_candidate(&self, run: &str, cid: &str) -> AppResult<String> {
        self.db.with(|c| {
            let job = get(c, run)?;
            if job.state != AiRunState::Succeeded
                || job.candidate_id.as_deref() != Some(cid)
                || job.applied_revision_id.is_some()
            {
                return Err(error("NOT_FOUND"));
            }
            project_id(c, run)
        })
    }
    pub fn apply_ai_candidate(&self, run: &str, cid: &str) -> AppResult<String> {
        let (id, update) = self.db.with(|c| {
            let tx = c.transaction()?;
            let job = get(&tx, run)?;
            if job.state != AiRunState::Succeeded || job.candidate_id.as_deref() != Some(cid) {
                return Err(error("NOT_FOUND"));
            }
            if let Some(id) = job.applied_revision_id {
                return Ok((id, None));
            }
            let project = project_id(&tx, run)?;
            let p = projects::check_base(&tx, &project, &job.base_revision_id)?;
            let proposal = load_proposal(&tx, &self.store, &project, run, cid)?;
            let assets = projects::revision_assets(&tx, &job.base_revision_id)?;
            for text in proposal.sources.values() {
                self.store.put(text.as_bytes())?;
            }
            let rev = projects::commit_revision(&tx, &p, "ai", &proposal.manifest, &assets)?;
            tx.execute(
                "UPDATE ai_runs SET applied_revision_id=?,sequence=sequence+1 WHERE id=?",
                params![rev.id, run],
            )?;
            let updated = get(&tx, run)?;
            tx.commit()?;
            Ok((rev.id, Some(updated)))
        })?;
        if let Some(view) = update {
            self.emit(&view);
        }
        Ok(id)
    }
}
