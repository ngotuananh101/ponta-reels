use crate::{
    contracts::{
        build_source_manifest, create_manifest, is_editable_source, read_editable_sources,
        sha256_hex, validate_path, verify_manifest, ContractError, Manifest, ManifestFile,
        MAX_BUNDLE_BYTES,
    },
    db::{new_id, now_ms, Db},
    storage::{collect_referenced, BlobStore},
    AppError, AppResult,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
};
use zip::{write::SimpleFileOptions, ZipWriter};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub current_revision_id: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionSummary {
    pub id: String,
    pub created_at: i64,
    pub source: String,
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionDetail {
    pub id: String,
    pub created_at: i64,
    pub source: String,
    pub manifest: Manifest,
    pub files: BTreeMap<String, String>,
    pub assets: BTreeMap<String, String>,
}

#[derive(Clone)]
pub struct ProjectService {
    db: Db,
    store: BlobStore,
    template_dir: Option<PathBuf>,
}

impl ProjectService {
    pub fn new(db: Db, store: BlobStore) -> Self {
        Self {
            db,
            store,
            template_dir: None,
        }
    }

    pub fn with_template_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.template_dir = Some(dir.into());
        self
    }

    pub fn list_projects(&self) -> AppResult<Vec<Project>> {
        self.db.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id,name,current_revision_id,created_at,updated_at FROM projects
                 ORDER BY updated_at DESC,id DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([], project_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn get_project(&self, id: &str) -> AppResult<Project> {
        self.db.with(|conn| project(conn, id))
    }

    // Keep blob publication and the commit of its references under the same
    // Db guard as deletion + GC, including when services share a cloned Db.
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> AppResult<T>) -> AppResult<T> {
        self.db.with(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let result = f(&tx)?;
            tx.commit()?;
            Ok(result)
        })
    }

    pub fn create_project(&self, name: &str) -> AppResult<Project> {
        let name = project_name(name)?;
        self.write(|tx| {
            let entries = match &self.template_dir {
                Some(dir) => stage_template_from(dir, &self.store)?,
                None => stage_template(&self.store)?,
            };
            let manifest = create_manifest(entries).map_err(|_| invalid_manifest())?;
            let id = new_id();
            let revision = RevisionSummary {
                id: new_id(),
                created_at: now_ms(),
                source: "template".into(),
                parent_id: None,
            };
            tx.execute(
                "INSERT INTO projects (id,name,current_revision_id,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?4)",
                params![id, name, revision.id, revision.created_at],
            )?;
            insert_revision(tx, &id, &revision, &manifest)?;
            project(tx, &id)
        })
    }

    pub fn rename_project(&self, id: &str, name: &str) -> AppResult<Project> {
        let name = project_name(name)?;
        self.write(|tx| {
            tx.execute(
                "UPDATE projects SET name=?2,updated_at=max(?3,updated_at+1) WHERE id=?1",
                params![id, name, now_ms()],
            )?;
            project(tx, id)
        })
    }

    pub fn list_revisions(&self, project_id: &str) -> AppResult<Vec<RevisionSummary>> {
        self.db.with(|conn| {
            project(conn, project_id)?;
            let mut stmt = conn.prepare(
                "SELECT id,created_at,source,parent_id FROM revisions WHERE project_id=?1
                 ORDER BY created_at DESC,id DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([project_id], summary_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn get_revision(&self, project_id: &str, revision_id: &str) -> AppResult<RevisionDetail> {
        self.db.with(|conn| {
            let (r, manifest) = revision(conn, project_id, revision_id)?;
            Ok(RevisionDetail {
                id: r.id,
                created_at: r.created_at,
                source: r.source,
                files: read_editable_sources(&manifest, &self.store)?,
                assets: revision_assets(conn, revision_id)?,
                manifest,
            })
        })
    }

    pub fn create_revision(
        &self,
        project_id: &str,
        base_revision_id: &str,
        files: BTreeMap<String, String>,
        assets: BTreeMap<String, String>,
    ) -> AppResult<RevisionSummary> {
        self.write(|tx| {
            let p = check_base(tx, project_id, base_revision_id)?;
            let (_, base) = revision(tx, project_id, base_revision_id)?;
            let attached = revision_assets(tx, base_revision_id)?;
            // Only previous attachments are replaceable. The incoming map is
            // complete: omission detaches, and fixed template paths stay fixed.
            let mut fixed: Vec<_> = base
                .files
                .into_iter()
                .filter(|f| !is_editable_source(&f.path) && !attached.contains_key(&f.path))
                .collect();
            for (path, id) in &assets {
                fixed.push(asset_entry(tx, path, id)?);
            }
            let manifest = build_source_manifest(&files, fixed).map_err(|err| match err {
                ContractError::BundleTooLarge => bundle_too_large(),
                _ => AppError::new(
                    "INVALID_COMPOSITION",
                    "Composition paths, timing, dimensions, IDs or local dependencies are invalid",
                ),
            })?;
            for text in files.values() {
                self.store.put(text.as_bytes())?;
            }
            commit_revision(tx, &p, "editor", &manifest, &assets)
        })
    }

    pub fn restore_revision(
        &self,
        project_id: &str,
        revision_id: &str,
        base_revision_id: &str,
    ) -> AppResult<RevisionSummary> {
        self.write(|tx| {
            let p = check_base(tx, project_id, base_revision_id)?;
            let (_, manifest) = revision(tx, project_id, revision_id)?;
            let assets = revision_assets(tx, revision_id)?;
            commit_revision(tx, &p, "restore", &manifest, &assets)
        })
    }

    pub fn export_zip(&self, project_id: &str, revision_id: &str) -> AppResult<Vec<u8>> {
        self.db.with(|conn| {
            let (_, manifest) = revision(conn, project_id, revision_id)?;
            if manifest.files.iter().map(|file| file.bytes).sum::<u64>() > MAX_BUNDLE_BYTES {
                return Err(bundle_too_large());
            }
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            let export_error = || AppError::new("INTERNAL", "Cannot export revision");
            for entry in manifest.files {
                let bytes = self.store.read(&entry.sha256)?;
                if bytes.len() as u64 != entry.bytes || sha256_hex(&bytes) != entry.sha256 {
                    return Err(AppError::new("BLOB_INTEGRITY", "Invalid saved file bytes"));
                }
                zip.start_file(entry.path, SimpleFileOptions::default())
                    .map_err(|_| export_error())?;
                zip.write_all(&bytes).map_err(|_| export_error())?;
            }
            Ok(zip.finish().map_err(|_| export_error())?.into_inner())
        })
    }

    pub fn delete_project(&self, id: &str) -> AppResult<()> {
        // Foreign keys cascade to revisions, attachments, runs, candidates and jobs.
        self.delete_and_collect(id, "DELETE FROM projects WHERE id=?1")
    }

    pub fn clear_ai_history(&self, project_id: &str) -> AppResult<()> {
        self.delete_and_collect(project_id, "DELETE FROM ai_runs WHERE project_id=?1")
    }

    pub fn clear_render_history(&self, project_id: &str) -> AppResult<()> {
        self.delete_and_collect(project_id, "DELETE FROM render_jobs WHERE project_id=?1")
    }

    fn delete_and_collect(&self, id: &str, sql: &str) -> AppResult<()> {
        self.db.with(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            project(&tx, id)?;
            tx.execute(sql, [id])?;
            tx.commit()?;
            self.store.gc(&collect_referenced(conn)?)?;
            Ok(())
        })
    }
}

fn project_name(name: &str) -> AppResult<&str> {
    // ECMAScript String.trim includes BOM but excludes NEXT LINE.
    let name = name.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    if name.is_empty() || name.encode_utf16().count() > 120 {
        return Err(AppError::field(
            "INVALID_REQUEST",
            "Invalid project name",
            "name",
            "INVALID_NAME",
        ));
    }
    Ok(name)
}

fn project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        current_revision_id: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn project(conn: &Connection, id: &str) -> AppResult<Project> {
    conn.query_row(
        "SELECT id,name,current_revision_id,created_at,updated_at FROM projects WHERE id=?1",
        [id],
        project_row,
    )
    .optional()?
    .ok_or_else(|| AppError::new("NOT_FOUND", "Project not found"))
}

pub(crate) fn check_base(conn: &Connection, id: &str, base: &str) -> AppResult<Project> {
    let p = project(conn, id)?;
    if p.current_revision_id != base {
        return Err(AppError::new(
            "STALE_REVISION",
            "The current revision has changed",
        ));
    }
    Ok(p)
}

fn summary_row(row: &Row<'_>) -> rusqlite::Result<RevisionSummary> {
    Ok(RevisionSummary {
        id: row.get(0)?,
        created_at: row.get(1)?,
        source: row.get(2)?,
        parent_id: row.get(3)?,
    })
}

fn invalid_manifest() -> AppError {
    AppError::new("INVALID_MANIFEST", "Invalid saved manifest")
}

fn bundle_too_large() -> AppError {
    AppError::new("BUNDLE_TOO_LARGE", "Bundle exceeds size limit")
}

pub(crate) fn revision(
    conn: &Connection,
    project_id: &str,
    id: &str,
) -> AppResult<(RevisionSummary, Manifest)> {
    let (summary, json) = conn.query_row(
        "SELECT id,created_at,source,parent_id,manifest FROM revisions WHERE project_id=?1 AND id=?2",
        [project_id, id], |row| Ok((summary_row(row)?, row.get::<_, String>(4)?)),
    ).optional()?.ok_or_else(|| AppError::new("NOT_FOUND", "Revision not found"))?;
    let manifest = serde_json::from_str(&json).map_err(|_| invalid_manifest())?;
    Ok((
        summary,
        verify_manifest(&manifest).map_err(|_| invalid_manifest())?,
    ))
}

pub(crate) fn revision_assets(conn: &Connection, id: &str) -> AppResult<BTreeMap<String, String>> {
    let mut stmt =
        conn.prepare("SELECT path,asset_id FROM revision_assets WHERE revision_id=?1")?;
    let rows = stmt.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn insert_revision(
    tx: &Transaction<'_>,
    project_id: &str,
    r: &RevisionSummary,
    manifest: &Manifest,
) -> AppResult<()> {
    let json = serde_json::to_string(manifest).map_err(|_| invalid_manifest())?;
    tx.execute(
        "INSERT INTO revisions (id,project_id,parent_id,manifest,source,created_at)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![r.id, project_id, r.parent_id, json, r.source, r.created_at],
    )?;
    Ok(())
}

pub(crate) fn commit_revision(
    tx: &Transaction<'_>,
    p: &Project,
    source: &str,
    manifest: &Manifest,
    assets: &BTreeMap<String, String>,
) -> AppResult<RevisionSummary> {
    // Preserve revision ordering even for several commits in one millisecond.
    let r = RevisionSummary {
        id: new_id(),
        created_at: now_ms().max(p.updated_at.saturating_add(1)),
        source: source.into(),
        parent_id: Some(p.current_revision_id.clone()),
    };
    insert_revision(tx, &p.id, &r, manifest)?;
    for (path, id) in assets {
        tx.execute(
            "INSERT INTO revision_assets (revision_id,asset_id,path) VALUES (?1,?2,?3)",
            params![r.id, id, path],
        )?;
    }
    tx.execute(
        "UPDATE projects SET current_revision_id=?2,updated_at=?3 WHERE id=?1",
        params![p.id, r.id, r.created_at],
    )?;
    Ok(r)
}

/// Logical file extensions for uploaded media, shared with the asset domain.
pub fn asset_extensions(mime: &str) -> &'static [&'static str] {
    match mime {
        "image/png" => &[".png"],
        "image/jpeg" => &[".jpg", ".jpeg"],
        "image/webp" => &[".webp"],
        "image/gif" => &[".gif"],
        "audio/wav" | "audio/x-wav" => &[".wav"],
        "audio/mpeg" => &[".mp3"],
        "audio/ogg" => &[".ogg"],
        "video/mp4" => &[".mp4"],
        "video/webm" => &[".webm"],
        "font/woff2" => &[".woff2"],
        "font/woff" => &[".woff"],
        _ => &[],
    }
}

fn asset_entry(conn: &Connection, path: &str, id: &str) -> AppResult<ManifestFile> {
    let unavailable = || {
        AppError::new(
            "ASSET_UNAVAILABLE",
            "Asset or matching logical extension unavailable",
        )
    };
    validate_path(path).map_err(|_| unavailable())?;
    let (mime, sha256, bytes): (String, String, i64) = conn
        .query_row(
            "SELECT mime_type,sha256,bytes FROM assets WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(unavailable)?;
    let lower = path.to_ascii_lowercase();
    if !asset_extensions(&mime)
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return Err(unavailable());
    }
    Ok(ManifestFile {
        path: path.into(),
        sha256,
        bytes: bytes.try_into().map_err(|_| unavailable())?,
    })
}

fn template_error() -> AppError {
    AppError::new("INTERNAL", "Template resource unavailable")
}

fn stage_file(store: &BlobStore, path: &str, bytes: &[u8]) -> AppResult<ManifestFile> {
    let blob = store.put(bytes)?;
    Ok(ManifestFile {
        path: path.into(),
        sha256: blob.sha256,
        bytes: blob.bytes,
    })
}

/// Stage only known files from the packaged resource directory. Call under Db::with.
pub fn stage_template_from(dir: &Path, store: &BlobStore) -> AppResult<Vec<ManifestFile>> {
    [
        "index.html",
        "styles.css",
        "animation.js",
        "assets/mark.svg",
        "gsap.min.js",
        "assets/tone.wav",
    ]
    .into_iter()
    .map(|path| {
        let bytes = fs::read(dir.join(path)).map_err(|_| template_error())?;
        stage_file(store, path, &bytes)
    })
    .collect()
}

/// Development fallback. Release builds must inject the packaged template directory.
#[cfg(debug_assertions)]
pub fn stage_template(store: &BlobStore) -> AppResult<Vec<ManifestFile>> {
    let gsap = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../node_modules/gsap/dist/gsap.min.js"),
    )
    .map_err(|_| template_error())?;
    macro_rules! demo {
        ($path:literal) => {
            stage_file(
                store,
                $path,
                include_bytes!(concat!("../../../../fixtures/demo/", $path)),
            )?
        };
    }
    Ok(vec![
        demo!("index.html"),
        demo!("styles.css"),
        demo!("animation.js"),
        demo!("assets/mark.svg"),
        stage_file(store, "gsap.min.js", &gsap)?,
        stage_file(store, "assets/tone.wav", &tone())?,
    ])
}

#[cfg(not(debug_assertions))]
pub fn stage_template(_: &BlobStore) -> AppResult<Vec<ManifestFile>> {
    Err(template_error())
}

#[cfg(any(debug_assertions, test))]
fn tone() -> Vec<u8> {
    const RATE: u32 = 48_000;
    const LENGTH: u32 = RATE * 5 * 2;
    let mut out = Vec::with_capacity(44 + LENGTH as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(LENGTH + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // Mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&LENGTH.to_le_bytes());
    for frame in 0..LENGTH / 2 {
        let phase = std::f64::consts::TAU * 440.0 * f64::from(frame) / f64::from(RATE);
        let sample = (3000.0 * phase.sin() + 0.5).floor() as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_db;
    use std::{fs, io::Read, sync::Barrier};
    use tempfile::TempDir;

    const HTML: &str = r#"<div data-composition-id="sample" data-width="1280" data-height="720" data-duration="5"></div>"#;
    const TEMPLATE: [(&str, &[u8]); 6] = [
        ("index.html", HTML.as_bytes()),
        ("animation.js", b"// start"),
        ("styles.css", b"body{}"),
        ("assets/mark.svg", b"<svg/>"),
        ("gsap.min.js", b"// runtime"),
        ("assets/tone.wav", b"\xff\0\x01"),
    ];

    fn setup() -> (TempDir, ProjectService) {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("template");
        fs::create_dir_all(dir.join("assets")).unwrap();
        for (path, data) in TEMPLATE {
            fs::write(dir.join(path), data).unwrap();
        }
        let db = Db::new(open_db(&temp.path().join("test.sqlite")).unwrap());
        let store = BlobStore::new(temp.path().join("blobs")).unwrap();
        (temp, ProjectService::new(db, store).with_template_dir(dir))
    }

    fn files() -> BTreeMap<String, String> {
        BTreeMap::from([("index.html".into(), HTML.into())])
    }

    fn asset(s: &ProjectService, path: &str, mime: &str) -> BTreeMap<String, String> {
        s.db.with(|c| {
            let blob = s.store.put(b"content").unwrap();
            c.execute(
                "INSERT INTO assets VALUES ('asset', 'example', ?1, ?2, ?3, 0)",
                params![mime, blob.sha256, blob.bytes as i64],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        BTreeMap::from([(path.into(), "asset".into())])
    }

    #[test]
    fn tone_matches_storage_template() {
        let bytes = tone();
        assert_eq!(bytes.len(), 480044);
        assert_eq!(
            sha256_hex(&bytes),
            "767965ae0a3e3c4eb1bb2d4c4324b8f6698f640b952a668878796a20916c637f"
        );
    }

    #[test]
    fn names_order_and_template_detail() {
        let (_tmp, s) = setup();
        assert_eq!(s.create_project(" \n").unwrap_err().code, "INVALID_REQUEST");
        let p = s.create_project(" First ").unwrap();
        assert_eq!(p.name, "First");
        assert_eq!(uuid::Uuid::parse_str(&p.id).unwrap().get_version_num(), 4);
        let r = s.get_revision(&p.id, &p.current_revision_id).unwrap();
        assert_eq!(r.source, "template");
        assert_eq!(r.files.len(), 3);
        assert_eq!(r.files["index.html"], HTML);
        assert!(r.assets.is_empty());
        assert_eq!(serde_json::to_value(&p).unwrap()["currentRevisionId"], r.id);
        let err = s.rename_project(&p.id, &"x".repeat(121)).unwrap_err();
        assert_eq!(err.code, "INVALID_REQUEST");
        assert!(err.fields.unwrap().contains_key("name"));
        let q = s.create_project("Second").unwrap();
        s.db.with(|c| {
            c.execute("UPDATE projects SET updated_at=0 WHERE id=?1", [&p.id])
                .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(s.list_projects().unwrap()[0].id, q.id);
        s.rename_project(&p.id, &format!(" {} ", "x".repeat(120)))
            .unwrap();
        assert_eq!(s.get_project(&p.id).unwrap().name, "x".repeat(120));
        assert!(s.get_project(&p.id).unwrap().updated_at > 0);
    }

    #[test]
    fn project_names_follow_javascript_trim_and_utf16_limits() {
        let (_tmp, s) = setup();
        for name in [" \u{feff} ".to_owned(), "\u{1d11e}".repeat(61)] {
            assert_eq!(s.create_project(&name).unwrap_err().code, "INVALID_REQUEST");
        }
        let p = s.create_project("\u{feff} My project \u{0085}").unwrap();
        assert_eq!(p.name, "My project \u{0085}");
    }

    #[test]
    fn failed_template_revision_rolls_back_project() {
        let (_tmp, s) = setup();
        s.db.with(|c| {
            c.execute_batch(
                "CREATE TRIGGER reject BEFORE INSERT ON revisions
                 BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        assert!(s.create_project("Test").is_err());
        assert!(s.list_projects().unwrap().is_empty());
    }

    #[test]
    fn invalid_edits_never_advance_head() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let base = &p.current_revision_id;
        let check = |files, assets| {
            s.create_revision(&p.id, base, files, assets)
                .unwrap_err()
                .code
        };
        asset(&s, "bad.jpg", "image/png");
        for (path, id) in [
            ("bad.jpg", "asset"),
            ("../bad.png", "asset"),
            ("ok.png", "missing"),
        ] {
            assert_eq!(
                check(files(), BTreeMap::from([(path.into(), id.into())])),
                "ASSET_UNAVAILABLE"
            );
        }
        assert_eq!(
            check(BTreeMap::new(), BTreeMap::new()),
            "INVALID_COMPOSITION"
        );
        let mut large = files();
        for i in 0..5 {
            large.insert(format!("{i}.js"), "x".repeat(500_000));
        }
        assert_eq!(check(large, BTreeMap::new()), "BUNDLE_TOO_LARGE");
        assert_eq!(s.list_revisions(&p.id).unwrap().len(), 1);
        assert_eq!(s.get_project(&p.id).unwrap().current_revision_id, *base);
    }

    #[test]
    fn cannot_replace_template_asset_by_attachment() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let assets = asset(&s, "assets/tone.wav", "audio/x-wav");
        assert_eq!(
            s.create_revision(&p.id, &p.current_revision_id, files(), assets)
                .unwrap_err()
                .code,
            "INVALID_COMPOSITION"
        );
    }

    #[test]
    fn detach_and_restore_use_full_attachment_map_and_current_parent() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let attached = asset(&s, "art/photo.JPG", "image/jpeg");
        let r = s
            .create_revision(&p.id, &p.current_revision_id, files(), attached.clone())
            .unwrap();
        let head = s.get_project(&p.id).unwrap();
        assert_eq!(head.current_revision_id, r.id);
        assert!(head.updated_at > p.updated_at);
        assert_eq!(r.source, "editor");
        assert_eq!(r.parent_id.as_ref(), Some(&p.current_revision_id));
        let saved = s.get_revision(&p.id, &r.id).unwrap();
        assert_eq!(saved.assets, attached);
        assert_eq!(saved.files, files());
        let next = s
            .create_revision(&p.id, &r.id, files(), BTreeMap::new())
            .unwrap();
        let detached = s.get_revision(&p.id, &next.id).unwrap();
        assert!(detached.assets.is_empty());
        assert!(!detached
            .manifest
            .files
            .iter()
            .any(|e| e.path == "art/photo.JPG"));
        assert!(detached
            .manifest
            .files
            .iter()
            .any(|e| e.path == "gsap.min.js"));
        assert_eq!(
            s.restore_revision(&p.id, &r.id, &r.id).unwrap_err().code,
            "STALE_REVISION"
        );
        let restored = s.restore_revision(&p.id, &r.id, &next.id).unwrap();
        let detail = s.get_revision(&p.id, &restored.id).unwrap();
        assert_eq!(detail.source, "restore");
        assert_eq!(detail.manifest, saved.manifest);
        assert_eq!(detail.assets, attached);
        let history = s.list_revisions(&p.id).unwrap();
        assert_eq!(history.len(), 4);
        assert_eq!(history[0].id, restored.id);
        assert_eq!(history[0].parent_id.as_ref(), Some(&next.id));
        assert_eq!(
            s.get_project(&p.id).unwrap().current_revision_id,
            restored.id
        );
    }

    #[test]
    fn racing_same_base_has_one_winner() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let barrier = Barrier::new(2);
        let save = || {
            barrier.wait();
            s.create_revision(&p.id, &p.current_revision_id, files(), BTreeMap::new())
        };
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(save);
            let b = save();
            (a.join().unwrap(), b)
        });
        let (ok, err) = if a.is_ok() { (a, b) } else { (b, a) };
        assert_eq!(
            ok.unwrap().id,
            s.get_project(&p.id).unwrap().current_revision_id
        );
        assert_eq!(err.unwrap_err().code, "STALE_REVISION");
        assert_eq!(s.list_revisions(&p.id).unwrap().len(), 2);
    }

    #[test]
    fn export_exact_bytes_and_reject_cross_project_revision() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let q = s.create_project("Q").unwrap();
        let id = &p.current_revision_id;
        let bytes = s.export_zip(&p.id, id).unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(zip.len(), TEMPLATE.len());
        for (path, expected) in TEMPLATE {
            let mut data = vec![];
            zip.by_name(path).unwrap().read_to_end(&mut data).unwrap();
            assert_eq!(data, expected);
        }
        assert_eq!(s.export_zip(&q.id, id).unwrap_err().code, "NOT_FOUND");
        assert_eq!(s.get_revision(&q.id, id).unwrap_err().code, "NOT_FOUND");
        assert_eq!(
            s.restore_revision(&q.id, id, &q.current_revision_id)
                .unwrap_err()
                .code,
            "NOT_FOUND"
        );
    }

    #[test]
    fn export_checks_noneditable_digest_and_manifest_hash() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let id = &p.current_revision_id;
        let hash = sha256_hex(b"\xff\0\x01");
        let path = s.store.root.join(&hash[..2]).join(hash);
        fs::remove_file(&path).unwrap();
        fs::write(path, b"bad").unwrap();
        assert_eq!(s.export_zip(&p.id, id).unwrap_err().code, "BLOB_INTEGRITY");
        s.db.with(|c| {
            c.execute(
                "UPDATE revisions SET manifest=json_set(manifest, '$.hash', 'wrong')",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            s.export_zip(&p.id, id).unwrap_err().code,
            "INVALID_MANIFEST"
        );
        assert_eq!(
            s.create_revision(&p.id, id, files(), BTreeMap::new())
                .unwrap_err()
                .code,
            "INVALID_MANIFEST"
        );
    }

    fn seed_history(s: &ProjectService, p: &Project) -> String {
        s.db.with(|c| {
            let output = s.store.put(p.id.as_bytes())?;
            c.execute(
                "INSERT INTO ai_runs (id,project_id,base_revision_id,prompt,idempotency_key,
                 request_hash,state,created_at) VALUES (?1,?1,?2,?3,?1,'hash','succeeded',0)",
                params![p.id, p.current_revision_id, p.name],
            )?;
            c.execute(
                "INSERT INTO ai_candidates VALUES (?1,?1,'{}','[]',0)",
                [&p.id],
            )?;
            c.execute(
                "INSERT INTO render_jobs (id,project_id,revision_id,idempotency_key,request_hash,
                 parameters,state,output_hash,created_at,updated_at)
                 VALUES (?1,?1,?2,?1,'hash','{}','succeeded',?3,0,0)",
                params![p.id, p.current_revision_id, output.sha256],
            )?;
            Ok(output.sha256)
        })
        .unwrap()
    }

    fn count(s: &ProjectService, table: &str) -> i64 {
        s.db.with(|c| {
            Ok(
                c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap(),
            )
        })
        .unwrap()
    }

    #[test]
    fn clear_histories_independently_preserves_other_prompt_and_output() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let q = s.create_project("Keep my prompt").unwrap();
        let removed = seed_history(&s, &p);
        let kept = seed_history(&s, &q);
        let orphan = s.store.put(b"orphan").unwrap();
        s.clear_ai_history(&p.id).unwrap();
        assert!(s.store.read(&orphan.sha256).is_err());
        assert_eq!(count(&s, "ai_runs"), 1);
        assert_eq!(count(&s, "ai_candidates"), 1);
        assert_eq!(count(&s, "render_jobs"), 2);
        assert!(s.store.read(&removed).is_ok());
        s.clear_render_history(&p.id).unwrap();
        assert_eq!(count(&s, "render_jobs"), 1);
        assert!(s.store.read(&removed).is_err());
        assert_eq!(s.store.read(&kept).unwrap(), q.id.as_bytes());
        let prompt: String =
            s.db.with(|c| {
                Ok(c.query_row(
                    "SELECT prompt FROM ai_runs WHERE project_id=?1",
                    [&q.id],
                    |r| r.get(0),
                )
                .unwrap())
            })
            .unwrap();
        assert_eq!(prompt, q.name);
        assert_eq!(s.list_projects().unwrap().len(), 2);
        s.get_revision(&p.id, &p.current_revision_id).unwrap();
        s.get_revision(&q.id, &q.current_revision_id).unwrap();
    }

    #[test]
    fn permanent_delete_cascades_and_only_collects_unreferenced_blobs() {
        let (_tmp, s) = setup();
        let p = s.create_project("P").unwrap();
        let q = s.create_project("Q").unwrap();
        let removed = seed_history(&s, &p);
        let kept = seed_history(&s, &q);
        let mut edit = files();
        edit.insert("unique.css".into(), "/* unique */".into());
        s.create_revision(
            &p.id,
            &p.current_revision_id,
            edit,
            asset(&s, "photo.png", "image/png"),
        )
        .unwrap();
        assert_eq!(count(&s, "revision_assets"), 1);
        let unique = sha256_hex(b"/* unique */");
        assert!(s.store.read(&unique).is_ok());
        s.delete_project(&p.id).unwrap();
        assert_eq!(s.get_project(&p.id).unwrap_err().code, "NOT_FOUND");
        assert_eq!(count(&s, "revision_assets"), 0);
        for table in [
            "projects",
            "revisions",
            "ai_runs",
            "ai_candidates",
            "render_jobs",
            "assets",
        ] {
            assert_eq!(count(&s, table), 1, "{table}");
        }
        assert!(s.store.read(&removed).is_err());
        assert!(s.store.read(&unique).is_err());
        assert!(s.store.read(&kept).is_ok());
        assert!(s.store.read(&sha256_hex(b"content")).is_ok());
        s.export_zip(&q.id, &q.current_revision_id).unwrap();
    }
}
