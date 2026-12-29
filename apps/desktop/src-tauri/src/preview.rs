//! Short-lived preview grants are local to this instance and never persisted.
use crate::{
    ai::candidates::load_proposal,
    contracts::{sha256_hex, validate_path},
    db::{now_ms, Db},
    projects,
    storage::BlobStore,
    AppError,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use http::{Request, Response};
use rand::{rngs::OsRng, RngCore};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{LazyLock, Mutex},
};
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub const ORIGIN: &str = "https://ponta-preview.localhost";
#[cfg(not(windows))]
pub const ORIGIN: &str = "ponta-preview://localhost";
#[derive(Clone)]
enum Target {
    Revision(String),
    Candidate { run: String, candidate: String },
}
#[derive(Clone)]
struct Grant {
    project: String,
    target: Target,
    expires_at: i64,
}
#[derive(Default)]
pub struct PreviewRegistry {
    grants: Mutex<HashMap<String, Grant>>,
}
impl PreviewRegistry {
    fn issue(&self, project: &str, target: Target) -> String {
        let mut random = [0; 32];
        OsRng.fill_bytes(&mut random);
        let token = URL_SAFE_NO_PAD.encode(random);
        let now = now_ms();
        let mut map = self.grants.lock().unwrap();
        map.retain(|_, g| g.expires_at > now);
        map.insert(
            token.clone(),
            Grant {
                project: project.into(),
                target,
                expires_at: now + 900_000,
            },
        );
        token
    }
    pub fn issue_revision(&self, project: &str, rev: &str) -> String {
        self.issue(project, Target::Revision(rev.into()))
    }
    pub fn issue_candidate(&self, project: &str, run: &str, candidate: &str) -> String {
        self.issue(
            project,
            Target::Candidate {
                run: run.into(),
                candidate: candidate.into(),
            },
        )
    }
    pub fn revoke_token(&self, t: &str) {
        self.grants.lock().unwrap().remove(t);
    }
    pub fn revoke_project(&self, id: &str) {
        self.grants.lock().unwrap().retain(|_, g| g.project != id);
    }
    pub fn revoke_all(&self) {
        self.grants.lock().unwrap().clear();
    }
}
pub struct PreviewDeps {
    db: Db,
    store: BlobStore,
    player_js: Vec<u8>,
    runtime_js: Vec<u8>,
}
impl PreviewDeps {
    pub fn load(db: Db, store: BlobStore, root: &Path) -> std::io::Result<Self> {
        Ok(Self {
            db,
            store,
            player_js: fs::read(root.join("preview/player.js"))?,
            runtime_js: fs::read(root.join("preview/runtime.js"))?,
        })
    }
}
fn mime(path: &str) -> Option<&'static str> {
    Some(
        match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "html" => "text/html; charset=utf-8",
            "js" => "text/javascript; charset=utf-8",
            "css" => "text/css; charset=utf-8",
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "jpeg" | "jpg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "ogg" => "audio/ogg",
            "mp4" => "video/mp4",
            "webm" => "video/webm",
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            _ => return None,
        },
    )
}
fn inject(bytes: Vec<u8>, path: &str) -> Option<Vec<u8>> {
    static END: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)</body\s*>").unwrap());
    let mut html = String::from_utf8(bytes).ok()?;
    let pos = END.find(&html).map_or(html.len(), |m| m.start());
    let up = "../".repeat(path.matches('/').count());
    html.insert_str(
        pos,
        &format!(r#"<script src="{up}__ponta_runtime.js"></script>"#),
    );
    Some(html.into_bytes())
}
// Ignore malformed and multi-range requests. An unsatisfiable single range is 416.
fn range(value: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some((unit, r)) = value.split_once('=') else {
        return Ok(None);
    };
    let Some((a, b)) = r.split_once('-') else {
        return Ok(None);
    };
    if !unit.eq_ignore_ascii_case("bytes")
        || (a.is_empty() && b.is_empty())
        || !a.bytes().chain(b.bytes()).all(|n| n.is_ascii_digit())
    {
        return Ok(None);
    }
    let end = b.parse::<u64>().unwrap_or(u64::MAX);
    let (start, end) = if a.is_empty() {
        (size.saturating_sub(end), u64::MAX)
    } else {
        (a.parse().unwrap_or(u64::MAX), end)
    };
    if end < start {
        return Ok(None);
    }
    if start >= size {
        return Err(());
    }
    Ok(Some((start, end.min(size - 1))))
}
fn headers(csp: &str) -> http::response::Builder {
    Response::builder()
        .header("Cache-Control", "private, no-store")
        .header("Referrer-Policy", "no-referrer")
        .header("X-Content-Type-Options", "nosniff")
        .header(
            "Permissions-Policy",
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
        )
        .header("Content-Security-Policy", csp)
}
pub fn preview_response(
    reg: &PreviewRegistry,
    req: &Request<Vec<u8>>,
    deps: &PreviewDeps,
) -> Response<Vec<u8>> {
    serve(reg, req, deps).unwrap_or_else(|| {
        headers("default-src 'none'; frame-ancestors 'none'")
            .status(404)
            .body(vec![])
            .unwrap()
    })
}
fn serve(
    reg: &PreviewRegistry,
    req: &Request<Vec<u8>>,
    deps: &PreviewDeps,
) -> Option<Response<Vec<u8>>> {
    if req.method() != "GET" || req.uri().query().is_some() {
        return None;
    }
    let mut path = req.uri().path().strip_prefix('/')?.splitn(3, '/');
    let (kind, token, part) = (path.next()?, path.next()?, path.next()?);
    let g = reg.grants.lock().ok()?.get(token)?.clone();
    if g.expires_at <= now_ms() {
        return None;
    }
    let (manifest, mut sources) = deps
        .db
        .with(|c| match (&g.target, kind) {
            (Target::Revision(id), "preview") => {
                Ok((projects::revision(c, &g.project, id)?.1, HashMap::new()))
            }
            (Target::Candidate { run, candidate }, "candidate-preview") => {
                if !c.query_row(
                    "SELECT applied_revision_id IS NULL FROM ai_runs WHERE id=?",
                    [run],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Err(AppError::new("NOT_FOUND", "Review closed"));
                }
                let proposed = load_proposal(c, &deps.store, &g.project, run, candidate)?;
                Ok((proposed.manifest, proposed.sources.into_iter().collect()))
            }
            _ => Err(AppError::new("NOT_FOUND", "Invalid preview")),
        })
        .ok()?;
    let parent = if cfg!(windows) {
        "https://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    let ancestors = format!("frame-ancestors {parent} {ORIGIN}");
    let shell = format!("default-src 'none'; {ancestors}; script-src 'self'; frame-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'");
    let content = format!("sandbox allow-scripts; default-src 'none'; {ancestors}; script-src {ORIGIN} 'unsafe-inline'; style-src {ORIGIN} 'unsafe-inline'; img-src {ORIGIN} data:; media-src {ORIGIN} blob:; font-src {ORIGIN}; frame-src 'self'; base-uri 'none'; form-action 'none'");
    let asset = |name: &str, body: &[u8], policy: &str| {
        headers(policy)
            .header("Content-Type", mime(name)?)
            .body(body.to_vec())
            .ok()
    };
    match part {
        "" => return asset("shell.html", include_bytes!("preview/shell.html"), &shell),
        "player.js" => return asset(part, &deps.player_js, &shell),
        "shell.js" => return asset(part, include_bytes!("preview/shell.js"), &shell),
        "content/__ponta_runtime.js" => return asset(part, &deps.runtime_js, &content),
        _ => {}
    }
    let name = part.strip_prefix("content/")?;
    validate_path(name).ok()?;
    let file = manifest.files.iter().find(|f| f.path == name)?;
    let ty = mime(name)?;
    let size = file.bytes;
    let mut response = headers(&content).header("Content-Type", ty);
    if ty.starts_with("audio/") || ty.starts_with("video/") {
        response = response
            .header("Accept-Ranges", "bytes")
            .header("Access-Control-Allow-Origin", "null");
        if !req.headers().contains_key("if-range") {
            match range(
                req.headers()
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default(),
                size,
            ) {
                Err(()) => {
                    return response
                        .status(416)
                        .header("Content-Range", format!("bytes */{size}"))
                        .body(vec![])
                        .ok()
                }
                Ok(Some((start, end))) => {
                    let bytes = deps.store.read_range(&file.sha256, start, end).ok()?;
                    if bytes.len() as u64 != end - start + 1 {
                        return None;
                    }
                    return response
                        .status(206)
                        .header("Content-Range", format!("bytes {start}-{end}/{size}"))
                        .header("Content-Length", bytes.len())
                        .body(bytes)
                        .ok();
                }
                Ok(None) => {}
            }
        }
    }
    let mut bytes = match sources.remove(name) {
        Some(text) => text.into_bytes(),
        None => deps.store.read(&file.sha256).ok()?,
    };
    if bytes.len() as u64 != size || sha256_hex(&bytes) != file.sha256 {
        return None;
    }
    if ty.starts_with("text/html") {
        bytes = inject(bytes, name)?;
    }
    response
        .header("Content-Length", bytes.len())
        .body(bytes)
        .ok()
}
