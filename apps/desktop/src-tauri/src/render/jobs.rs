use super::*;
use crate::{
    contracts::{inspect_composition, sha256_hex, validate_idempotency_key, Limits},
    db::{self, new_id, now_ms, Db},
    events::EventSink,
    projects::{revision, ProjectService},
    storage::{open_blob, BlobStore},
    AppError, AppResult,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderJobView {
    pub job_id: String,
    pub project_id: String,
    pub revision_id: String,
    pub state: String,
    pub phase: Option<String>,
    pub progress: Option<u8>,
    pub attempt: i64,
    pub sequence: i64,
    pub error_code: Option<String>,
}
fn view(row: &Row<'_>) -> rusqlite::Result<RenderJobView> {
    Ok(RenderJobView {
        job_id: row.get("id")?,
        project_id: row.get("project_id")?,
        revision_id: row.get("revision_id")?,
        state: row.get("state")?,
        phase: row.get("phase")?,
        progress: None,
        attempt: row.get("attempt")?,
        sequence: row.get("sequence")?,
        error_code: row.get("error_code")?,
    })
}
fn get(c: &Connection, id: &str) -> AppResult<RenderJobView> {
    c.query_row("SELECT * FROM render_jobs WHERE id=?", [id], view)
        .optional()?
        .ok_or_else(|| AppError::new("NOT_FOUND", "Render not found"))
}
fn failure() -> AppError {
    AppError::new(FAILED, "Render failed")
}
struct Active {
    id: String,
    signal: CancellationToken,
    done: CancellationToken,
}
#[derive(Default)]
struct Worker {
    slot: tokio::sync::Mutex<()>,
    active: Mutex<Option<Active>>,
    closed: AtomicBool,
}
#[derive(Clone)]
pub struct RenderService {
    db: Db,
    store: BlobStore,
    launch: Arc<RenderLaunch>,
    events: Arc<dyn EventSink>,
    worker: Arc<Worker>,
}
impl RenderService {
    pub fn new(db: Db, store: BlobStore, launch: RenderLaunch, events: Arc<dyn EventSink>) -> Self {
        Self {
            db,
            store,
            launch: Arc::new(launch),
            events,
            worker: Arc::default(),
        }
    }
    fn emit(&self, j: &RenderJobView) {
        self.events.emit("render-job-updated", json!(j));
    }
    pub fn get_render(&self, id: &str) -> AppResult<RenderJobView> {
        self.db.with(|c| get(c, id))
    }
    pub fn list_renders(&self, project: &str) -> AppResult<Vec<RenderJobView>> {
        self.list_renders_filtered(Some(project))
    }
    pub(crate) fn list_renders_filtered(
        &self,
        project: Option<&str>,
    ) -> AppResult<Vec<RenderJobView>> {
        self.db.with(|c| {
            let mut q = c.prepare("SELECT * FROM render_jobs WHERE (?1 IS NULL OR project_id=?1) ORDER BY created_at DESC,id DESC LIMIT 100")?;
            let rows = q.query_map([project], view)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
    pub fn start_render(
        &self,
        project: &str,
        rev: &str,
        p: RenderParameters,
        key: &str,
    ) -> AppResult<RenderJobView> {
        validate_idempotency_key(key)?;
        let hash = sha256_hex(
            json!([project, rev, "mp4", p.fps(), p.quality()])
                .to_string()
                .as_bytes(),
        );
        let (job, created) = self.db.with(|c| {
            if self.worker.closed.load(Ordering::Acquire) {
                return Err(AppError::new("SHUTTING_DOWN", "Application is closing"));
            }
            let existing = c.query_row("SELECT id,request_hash FROM render_jobs WHERE idempotency_key=?", [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()?;
            if let Some((id, h)) = existing {
                if hash != h {
                    return Err(AppError::new("IDEMPOTENCY_CONFLICT", "Key already used"));
                }
                return Ok((get(c, &id)?, false));
            }
            revision(c, project, rev)?;
            if c.query_row("SELECT EXISTS(SELECT 1 FROM render_jobs WHERE project_id=? AND state IN ('running','queued','cancelling'))", [project], |r| r.get::<_, bool>(0))? {
                return Err(AppError::new("PROJECT_BUSY", "A render is already active"));
            }
            let id = new_id();
            c.execute("INSERT INTO render_jobs (id,project_id,revision_id,idempotency_key,request_hash,parameters,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?7)", params![id, project, rev, key, hash, json!(p).to_string(), now_ms()])?;
            Ok((get(c, &id)?, true))
        })?;
        if created {
            self.emit(&job);
            self.resume_queued()?;
        }
        Ok(job)
    }
    // Every insertion schedules a drain, including arrivals as another drain exits.
    // SQLite owns the FIFO. Holding one permit across the drain avoids lost wakeups.
    pub fn resume_queued(&self) -> AppResult<()> {
        let service = self.clone();
        tokio::spawn(async move {
            let _slot = service.worker.slot.lock().await;
            loop {
                let (job, signal, done) = match service.claim() {
                    Ok(Some(work)) => work,
                    Ok(None) => break,
                    Err(_) => {
                        tracing::error!("Cannot claim render job");
                        break;
                    }
                };
                let id = &job.job_id;
                service.emit(&job);
                let result = service.run(&job, signal).await;
                let finished = service.finish(id, result);
                *service.worker.active.lock().unwrap() = None;
                done.cancel();
                match finished {
                    Ok(j) => service.emit(&j),
                    Err(_) => tracing::error!("Cannot finalize render job"),
                }
            }
        });
        Ok(())
    }
    fn claim(&self) -> AppResult<Option<(RenderJobView, CancellationToken, CancellationToken)>> {
        self.db.with(|c| {
            if self.worker.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            let Some(id) = c.query_row("SELECT id FROM render_jobs WHERE state='queued' ORDER BY created_at,rowid LIMIT 1", [], |r| r.get::<_, String>(0)).optional()? else { return Ok(None) };
            let now = now_ms();
            c.execute("UPDATE render_jobs SET state='running',phase='validating',error_code=NULL,finished_at=NULL,sequence=sequence+1,updated_at=?1,started_at=?1,deadline_at=?2 WHERE id=?3", params![now, now + RENDER_TIMEOUT_MS, id])?;
            let signal = CancellationToken::new();
            let done = CancellationToken::new();
            let job = get(c, &id)?;
            *self.worker.active.lock().unwrap() = Some(Active { id, signal: signal.clone(), done: done.clone() });
            Ok(Some((job, signal, done)))
        })
    }
    fn phase(&self, id: &str, phase: &str) -> Result<(), &'static str> {
        let job = self
            .db
            .with(|c| {
                if c.execute("UPDATE render_jobs SET phase=?,sequence=sequence+1,updated_at=? WHERE id=? AND state='running'", params![phase, now_ms(), id])? != 1 {
                    return Err(failure());
                }
                get(c, id)
            })
            .map_err(|_| FAILED)?;
        self.emit(&job);
        Ok(())
    }
    async fn run(
        &self,
        job: &RenderJobView,
        signal: CancellationToken,
    ) -> Result<(), &'static str> {
        let tmp = tempfile::Builder::new()
            .prefix("render-")
            .tempdir_in(&self.launch.cache_dir)
            .map_err(|_| FAILED)?;
        let deadline = Duration::from_millis(RENDER_TIMEOUT_MS as u64);
        let result = tokio::select! {
            biased;
            _ = signal.cancelled() => Err("CANCELLED"),
            result = tokio::time::timeout(deadline, self.run_in(job, tmp.path())) => result.unwrap_or(Err("TIMEOUT")),
        };
        // Dropping run_in kills the CLI. Chrome runs in a separate process group
        // and exits on pipe closure. Keep its profile alive while it shuts down.
        if matches!(result, Err("CANCELLED" | "TIMEOUT")) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        for delay in [20, 50, 100, 200, 400] {
            match tokio::fs::remove_dir_all(tmp.path()).await {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(_) => tokio::time::sleep(Duration::from_millis(delay)).await,
            }
        }
        // TempDir remains the last line of cleanup if this future is dropped.
        result
    }
    async fn run_in(&self, job: &RenderJobView, tmp: &Path) -> Result<(), &'static str> {
        let id = &job.job_id;
        let launch = &self.launch;
        let (manifest, params, soft) = self
            .db
            .with(|c| {
                let (_, manifest) = revision(c, &job.project_id, &job.revision_id)?;
                let text: String =
                    c.query_row("SELECT parameters FROM render_jobs WHERE id=?", [id], |r| {
                        r.get(0)
                    })?;
                Ok((
                    manifest,
                    serde_json::from_str::<RenderParameters>(&text).map_err(|_| failure())?,
                    db::software_rendering_only(c)?,
                ))
            })
            .map_err(|_| INVALID)?;
        let dir = tmp.join("input");
        let out = tmp.join("video.mp4");
        self.store
            .materialize(&manifest, &dir)
            .map_err(|_| INVALID)?;
        let source = fs::read_to_string(dir.join("index.html")).map_err(|_| INVALID)?;
        let paths = manifest.files.iter().map(|f| f.path.clone()).collect();
        let composition = inspect_composition(&source, "index.html", &paths, Limits::default())
            .map_err(|_| INVALID)?;
        tokio::time::timeout(Duration::from_secs(45), check(launch, &dir, tmp, soft))
            .await
            .map_err(|_| "TIMEOUT")??;
        self.phase(id, "rendering")?;
        let mut cmd = launch.command(&dir, tmp, soft)?;
        cmd.args(hyperframes_render_args(&out, &params, soft));
        let last = std::sync::atomic::AtomicU8::new(0);
        execute(&mut cmd, false, &|percent| {
            if last.fetch_max(percent, Ordering::Relaxed) < percent {
                self.events
                    .emit("render-progress", json!({"jobId":id,"percent":percent}));
            }
        })
        .await?;
        self.phase(id, "verifying")?;
        let info =
            verify_output(&launch.ffprobe, &launch.ffmpeg, &out, &params, composition).await?;
        self.phase(id, "publishing")?;
        // Serialize publish with GC and cancellation. A terminal row never references
        // a partial output, even if the file changed between decoding and publication.
        self.db
            .with(|c| {
                if get(c, id)?.state != "running" {
                    return Err(failure());
                }
                let mut file = open_blob(&out)?;
                let blob = self.store.put_reader(&mut file, MAX_OUTPUT_BYTES)?;
                if blob.sha256 != info.sha256 || blob.bytes != info.bytes {
                    return Err(failure());
                }
                c.execute("UPDATE render_jobs SET state='succeeded',phase='done',sequence=sequence+1,output_hash=?1,output_bytes=?2,output_duration_ms=?3,updated_at=?4,finished_at=?4 WHERE id=?5", params![blob.sha256, blob.bytes as i64, info.duration_ms, now_ms(), id])?;
                Ok(())
            })
            .map_err(|_| FAILED)
    }
    fn finish(&self, id: &str, result: Result<(), &str>) -> AppResult<RenderJobView> {
        self.db.with(|c| {
            if let Err(code) = result {
                c.execute("UPDATE render_jobs SET state=CASE WHEN state='cancelling' THEN 'cancelled' ELSE 'failed' END,phase='done',sequence=sequence+1,error_code=COALESCE(error_code,?1),updated_at=?2,finished_at=?2 WHERE id=?3 AND state IN ('running','cancelling')", params![code, now_ms(), id])?;
            }
            get(c, id)
        })
    }
    fn cancel(
        &self,
        id: &str,
        code: &str,
    ) -> AppResult<(RenderJobView, Option<CancellationToken>)> {
        let (j, done) = self.db.with(|c| {
            c.execute(
                "UPDATE render_jobs SET state=CASE WHEN state='queued' THEN 'cancelled' ELSE 'cancelling' END,phase=CASE WHEN state='queued' THEN 'done' ELSE phase END,sequence=sequence+1,error_code=?1,updated_at=?2,finished_at=CASE WHEN state='queued' THEN ?2 END WHERE id=?3 AND state IN ('queued','running','cancelling')",
                params![code, now_ms(), id],
            )?;
            let done = self.worker.active.lock().unwrap().as_ref().filter(|a| a.id == id).map(|a| {
                a.signal.cancel();
                a.done.clone()
            });
            Ok((get(c, id)?, done))
        })?;
        self.emit(&j);
        Ok((j, done))
    }
    pub fn cancel_render(&self, id: &str) -> AppResult<RenderJobView> {
        Ok(self.cancel(id, "CANCELLED")?.0)
    }
    fn active_ids(&self, project: Option<&str>) -> AppResult<Vec<String>> {
        self.db.with(|c| {
            let mut q = c.prepare("SELECT id FROM render_jobs WHERE (?1 IS NULL OR project_id=?1) AND state IN ('running','queued','cancelling') ORDER BY state='running'")?;
            let rows = q.query_map([project], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
    pub fn active_work(&self) -> AppResult<bool> {
        Ok(!self.active_ids(None)?.is_empty())
    }
    pub async fn cancel_project(&self, project: &str) -> AppResult<()> {
        for id in self.active_ids(Some(project))? {
            if let Some(done) = self.cancel(&id, "CANCELLED")?.1 {
                done.cancelled().await;
            }
        }
        Ok(())
    }
    pub async fn clear_render_history(&self, project: &str) -> AppResult<()> {
        self.cancel_project(project).await?;
        ProjectService::new(self.db.clone(), self.store.clone()).clear_render_history(project)
    }
    pub async fn shutdown_now(&self) -> AppResult<()> {
        self.worker.closed.store(true, Ordering::Release);
        for id in self.active_ids(None)? {
            self.cancel(&id, "CANCELLED_BY_QUIT")?;
        }
        let _slot = self.worker.slot.lock().await;
        Ok(())
    }
    fn output(&self, id: &str) -> AppResult<Option<(String, u64)>> {
        self.db.with(|c| {
            Ok(c.query_row(
                "SELECT output_hash,output_bytes FROM render_jobs WHERE id=? AND state='succeeded'",
                [id],
                |r| Ok((r.get(0)?, u64::from(r.get::<_, u32>(1)?))),
            )
            .optional()?)
        })
    }
    pub fn render_output_path(&self, id: &str) -> AppResult<Option<PathBuf>> {
        self.output(id)?
            .map(|(hash, len)| {
                if self.store.len(&hash)? != len {
                    return Err(failure());
                }
                self.store.blob_path(&hash)
            })
            .transpose()
    }
    pub fn copy_render_output_to(&self, id: &str, path: &Path) -> AppResult<()> {
        let (hash, len) = self
            .output(id)?
            .ok_or_else(|| AppError::new("NOT_FOUND", "Render unavailable"))?;
        let mut src = open_blob(&self.store.blob_path(&hash)?)?.take(MAX_OUTPUT_BYTES + 1);
        let mut dest = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(failure)?)
            .map_err(|_| failure())?;
        let mut digest = Sha256::new();
        let mut buf = vec![0; 65536];
        let mut size = 0;
        loop {
            let n = src.read(&mut buf).map_err(|_| failure())?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            size += n as u64;
            dest.write_all(&buf[..n]).map_err(|_| failure())?;
        }
        if size != len || size > MAX_OUTPUT_BYTES || hex::encode(digest.finalize()) != hash {
            return Err(failure());
        }
        dest.as_file().sync_all().map_err(|_| failure())?;
        dest.persist(path).map_err(|_| failure())?;
        Ok(())
    }
}
