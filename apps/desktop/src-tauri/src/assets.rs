use crate::{
    contracts::sha256_hex,
    db::{new_id, now_ms, Db},
    error::{AppError, AppResult},
    storage::{collect_referenced, BlobStore},
};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};

/// Upload cap in bytes, matching `maxUpload` in `apps/api/assets.ts`.
pub const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024;

/// Returns `(mime, extension)` for supported media based on magic bytes.
///
/// Uses `infer` matchers like `fileTypeFromBuffer` in `apps/api/assets.ts`.
/// `infer` 0.19 reports both WOFF and WOFF2 as `application/font-woff`; the
/// detected extension disambiguates them into `font/woff` / `font/woff2` so
/// they match the shared `asset_extensions` table.
pub fn media_kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    let kind = infer::get(bytes)?;
    match (kind.mime_type(), kind.extension()) {
        ("image/png", "png") => Some(("image/png", "png")),
        ("image/jpeg", "jpg") => Some(("image/jpeg", "jpg")),
        ("image/webp", "webp") => Some(("image/webp", "webp")),
        ("image/gif", "gif") => Some(("image/gif", "gif")),
        ("audio/x-wav", "wav") => Some(("audio/x-wav", "wav")),
        ("audio/mpeg", "mp3") => Some(("audio/mpeg", "mp3")),
        ("audio/ogg", "ogg") => Some(("audio/ogg", "ogg")),
        ("video/mp4", "mp4") => Some(("video/mp4", "mp4")),
        ("video/webm", "webm") => Some(("video/webm", "webm")),
        ("application/font-woff", "woff") => Some(("font/woff", "woff")),
        ("application/font-woff", "woff2") => Some(("font/woff2", "woff2")),
        _ => None,
    }
}

/// Sanitizes an uploaded asset name like `apps/api/assets.ts`: control
/// characters and path separators collapse to `_`, the result is capped at
/// 120 UTF-16 code units (matching JavaScript `String.prototype.slice`), and
/// an empty result falls back to `asset.<ext>`.
pub fn sanitize_asset_name(raw: &str, ext: &str) -> String {
    let mut replaced = String::new();
    let mut in_separator = false;
    for ch in raw.chars() {
        if ch <= '\u{1f}' || ch == '/' || ch == '\\' {
            if !in_separator {
                replaced.push('_');
                in_separator = true;
            }
        } else {
            replaced.push(ch);
            in_separator = false;
        }
    }
    if replaced.is_empty() {
        return format!("asset.{ext}");
    }
    if replaced.encode_utf16().count() <= 120 {
        return replaced;
    }
    let mut capped = String::new();
    let mut units = 0usize;
    for ch in replaced.chars() {
        let width = ch.len_utf16();
        if units + width > 120 {
            break;
        }
        capped.push(ch);
        units += width;
    }
    capped
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub bytes: u64,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSummary {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub bytes: u64,
}

#[derive(Clone)]
pub struct AssetService {
    db: Db,
    store: BlobStore,
}

fn media_unsupported() -> AppError {
    AppError::new("MEDIA_UNSUPPORTED", "Unsupported media file")
}

fn asset_not_found() -> AppError {
    AppError::new("NOT_FOUND", "Asset not found")
}

fn row_to_asset(row: &Row<'_>) -> rusqlite::Result<Asset> {
    let bytes: i64 = row.get(3)?;
    Ok(Asset {
        id: row.get(0)?,
        name: row.get(1)?,
        mime_type: row.get(2)?,
        bytes: bytes.max(0) as u64,
        created_at: row.get(4)?,
    })
}

fn row_to_summary(row: &Row<'_>) -> rusqlite::Result<AssetSummary> {
    let bytes: i64 = row.get(3)?;
    Ok(AssetSummary {
        id: row.get(0)?,
        name: row.get(1)?,
        mime_type: row.get(2)?,
        bytes: bytes.max(0) as u64,
    })
}

fn asset_row(conn: &Connection, id: &str) -> AppResult<Asset> {
    conn.query_row(
        "SELECT id,name,mime_type,bytes,created_at FROM assets WHERE id=?1",
        [id],
        row_to_asset,
    )
    .optional()?
    .ok_or_else(asset_not_found)
}

impl AssetService {
    pub fn new(db: Db, store: BlobStore) -> Self {
        Self { db, store }
    }

    pub fn upload(&self, bytes: &[u8], name: &str) -> AppResult<Asset> {
        if bytes.len() > MAX_UPLOAD_BYTES {
            return Err(AppError::new("ASSET_TOO_LARGE", "Asset is too large"));
        }
        let (mime, ext) = media_kind(bytes).ok_or_else(media_unsupported)?;
        let clean = sanitize_asset_name(name, ext);
        self.db.with(|conn| {
            let blob = self.store.put(bytes)?;
            let asset = Asset {
                id: new_id(),
                name: clean,
                mime_type: mime.to_string(),
                bytes: blob.bytes,
                created_at: now_ms(),
            };
            conn.execute(
                "INSERT INTO assets (id,name,mime_type,sha256,bytes,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    asset.id,
                    asset.name,
                    asset.mime_type,
                    blob.sha256,
                    asset.bytes as i64,
                    asset.created_at,
                ],
            )?;
            Ok(asset)
        })
    }

    pub fn list(&self) -> AppResult<Vec<AssetSummary>> {
        self.db.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id,name,mime_type,bytes FROM assets \
                 ORDER BY created_at DESC,id DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([], row_to_summary)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn read(&self, id: &str) -> AppResult<Vec<u8>> {
        let (asset, sha256) = self.db.with(|conn| {
            let asset = asset_row(conn, id)?;
            let sha: String =
                conn.query_row("SELECT sha256 FROM assets WHERE id=?1", [id], |row| {
                    row.get(0)
                })?;
            Ok((asset, sha))
        })?;
        let bytes = self.store.read(&sha256)?;
        if bytes.len() as u64 != asset.bytes || sha256_hex(&bytes) != sha256 {
            return Err(AppError::new("BLOB_INTEGRITY", "Invalid asset bytes"));
        }
        Ok(bytes)
    }

    pub fn delete(&self, id: &str) -> AppResult<()> {
        self.db.with(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            asset_row(&tx, id)?;
            tx.execute(
                "DELETE FROM assets WHERE id=?1 \
                 AND NOT EXISTS(SELECT 1 FROM revision_assets WHERE asset_id=?1)",
                [id],
            )?;
            if tx.changes() == 0 {
                return Err(AppError::new(
                    "ASSET_REFERENCED",
                    "Asset is referenced by a revision",
                ));
            }
            tx.commit()?;
            self.store.gc(&collect_referenced(conn)?)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{create_manifest, sha256_hex, Manifest, ManifestFile};
    use crate::db::{open_db, Db};
    use crate::projects::ProjectService;
    use crate::storage::BlobStore;
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::{mpsc, Barrier};
    use std::thread;
    use std::time::Duration;
    use tempfile::TempDir;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0";
    const WEBP: &[u8] = b"RIFF\0\0\0\0WEBP";
    const GIF: &[u8] = b"GIF89a";
    const WAV: &[u8] = b"RIFF\0\0\0\0WAVE";
    const MP3: &[u8] = b"ID3\x04\0\0";
    const OGG: &[u8] = b"OggS\0\x02\0\0";
    const MP4: &[u8] = b"\0\0\0\x18ftypavc1";
    const WEBM: &[u8] = b"\x1a\x45\xdf\xa3";
    const WOFF: &[u8] = b"wOFF\0\x01\0\0";
    const WOFF2: &[u8] = b"wOF2\0\x01\0\0";

    fn setup() -> (TempDir, AssetService) {
        let temp = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&temp.path().join("test.sqlite")).unwrap());
        let store = BlobStore::new(temp.path().join("blobs")).unwrap();
        (temp, AssetService::new(db, store))
    }

    fn png_with(tail: &[u8]) -> Vec<u8> {
        let mut bytes = PNG.to_vec();
        bytes.extend_from_slice(tail);
        bytes
    }

    fn raw_insert(service: &AssetService, id: &str, name: &str, bytes: i64, created_at: i64) {
        service
            .db
            .with(|conn| {
                conn.execute(
                    "INSERT INTO assets (id,name,mime_type,sha256,bytes,created_at) \
                     VALUES (?1,?2,'image/png',?3,?4,?5)",
                    rusqlite::params![id, name, sha256_hex(name.as_bytes()), bytes, created_at],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn insert_project_revision(db: &Db, project_id: &str, revision_id: &str, manifest: &Manifest) {
        let json = serde_json::to_string(manifest).unwrap();
        db.with(|conn| {
            conn.execute(
                "INSERT INTO projects (id,name,current_revision_id,created_at,updated_at) \
                 VALUES (?1,'P',?2,0,0)",
                rusqlite::params![project_id, revision_id],
            )?;
            conn.execute(
                "INSERT INTO revisions (id,project_id,parent_id,manifest,source,created_at) \
                 VALUES (?1,?2,NULL,?3,'template',0)",
                rusqlite::params![revision_id, project_id, json],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn attach_asset(db: &Db, revision_id: &str, asset_id: &str, path: &str) {
        db.with(|conn| {
            conn.execute(
                "INSERT INTO revision_assets (revision_id,asset_id,path) VALUES (?1,?2,?3)",
                rusqlite::params![revision_id, asset_id, path],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn media_kind_sniffs_supported_magic_and_normalizes_woff() {
        assert_eq!(MAX_UPLOAD_BYTES, 32 * 1024 * 1024);
        assert_eq!(media_kind(PNG), Some(("image/png", "png")));
        assert_eq!(media_kind(JPEG), Some(("image/jpeg", "jpg")));
        assert_eq!(media_kind(WEBP), Some(("image/webp", "webp")));
        assert_eq!(media_kind(GIF), Some(("image/gif", "gif")));
        assert_eq!(media_kind(WAV), Some(("audio/x-wav", "wav")));
        assert_eq!(media_kind(MP3), Some(("audio/mpeg", "mp3")));
        assert_eq!(media_kind(OGG), Some(("audio/ogg", "ogg")));
        assert_eq!(media_kind(MP4), Some(("video/mp4", "mp4")));
        assert_eq!(media_kind(WEBM), Some(("video/webm", "webm")));
        assert_eq!(media_kind(WOFF), Some(("font/woff", "woff")));
        assert_eq!(media_kind(WOFF2), Some(("font/woff2", "woff2")));
        for rejected in [
            b"<script>alert(1)</script>".as_slice(),
            b"<svg></svg>".as_slice(),
            b"".as_slice(),
            b"plain text".as_slice(),
        ] {
            assert_eq!(media_kind(rejected), None, "rejected {:?}", rejected);
        }
    }

    #[test]
    fn sanitize_asset_name_matches_typescript_replacement_slice_and_fallback() {
        assert_eq!(sanitize_asset_name("photo.png", "png"), "photo.png");
        assert_eq!(
            sanitize_asset_name("a/b\\c\0d\n.png", "png"),
            "a_b_c_d_.png"
        );
        assert_eq!(sanitize_asset_name("a//\\\\b", "png"), "a_b");
        assert_eq!(sanitize_asset_name("a/", "png"), "a_");
        assert_eq!(sanitize_asset_name("\n\n", "png"), "_");
        assert_eq!(sanitize_asset_name("", "png"), "asset.png");
        assert_eq!(sanitize_asset_name("", "woff2"), "asset.woff2");
        assert_eq!(
            sanitize_asset_name(&"a".repeat(121), "png"),
            "a".repeat(120)
        );
        assert_eq!(sanitize_asset_name("a\u{7f}b", "png"), "a\u{7f}b");
        let emoji = "😀".repeat(61);
        assert_eq!(sanitize_asset_name(&emoji, "png"), "😀".repeat(60));
        let boundary = format!("{}😀tail", "a".repeat(119));
        assert_eq!(sanitize_asset_name(&boundary, "png"), "a".repeat(119));
    }

    #[test]
    fn upload_puts_blob_and_row_with_sanitized_name_and_camel_case_json() {
        let (_temp, service) = setup();
        let data = png_with(b"unique-upload");
        let asset = service.upload(&data, "dir/photo\0\u{1}.png").unwrap();
        assert_eq!(asset.name, "dir_photo_.png");
        assert_eq!(asset.mime_type, "image/png");
        assert_eq!(asset.bytes, data.len() as u64);
        assert!(asset.created_at > 0);
        assert_eq!(
            uuid::Uuid::parse_str(&asset.id).unwrap().get_version_num(),
            4
        );
        assert_eq!(service.read(&asset.id).unwrap(), data);
        let sha = sha256_hex(&data);
        assert_eq!(service.store.read(&sha).unwrap(), data);
        let json = serde_json::to_value(&asset).unwrap();
        assert_eq!(json["mimeType"], "image/png");
        assert!(json.get("mime_type").is_none());
        assert_eq!(json["createdAt"].as_i64(), Some(asset.created_at));
        let fallback = service.upload(&png_with(b"fallback"), "").unwrap();
        assert_eq!(fallback.name, "asset.png");
        let listed = service.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|item| {
            item.id == asset.id
                && item.name == asset.name
                && item.mime_type == asset.mime_type
                && item.bytes == asset.bytes
        }));
    }

    #[test]
    fn upload_rejects_unsupported_media_without_rows_or_blobs() {
        let (_temp, service) = setup();
        let err = service
            .upload(b"<script>alert(1)</script>", "page.html")
            .unwrap_err();
        assert_eq!(err.code, "MEDIA_UNSUPPORTED");
        assert_eq!(
            service.upload(b"<svg></svg>", "art.svg").unwrap_err().code,
            "MEDIA_UNSUPPORTED"
        );
        assert!(service.list().unwrap().is_empty());
        let count: i64 = service
            .db
            .with(|conn| Ok(conn.query_row("SELECT count(*) FROM assets", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 0);
        assert!(fs::read_dir(&service.store.root).unwrap().next().is_none());
    }

    #[test]
    fn upload_enforces_cap_boundary_before_media_sniffing() {
        let (_temp, service) = setup();
        let mut exact = png_with(b"cap");
        exact.resize(MAX_UPLOAD_BYTES, 0);
        assert_eq!(exact.len(), MAX_UPLOAD_BYTES);
        let accepted = service.upload(&exact, "exact.png").unwrap();
        assert_eq!(accepted.bytes as usize, MAX_UPLOAD_BYTES);
        assert_eq!(service.read(&accepted.id).unwrap().len(), MAX_UPLOAD_BYTES);
        drop(exact);

        let mut over = vec![0u8; MAX_UPLOAD_BYTES + 1];
        over[..PNG.len()].copy_from_slice(PNG);
        assert_eq!(
            service.upload(&over, "over.png").unwrap_err().code,
            "ASSET_TOO_LARGE"
        );
        over[..PNG.len()].fill(0);
        assert_eq!(
            service.upload(&over, "invalid-over.bin").unwrap_err().code,
            "ASSET_TOO_LARGE"
        );
        assert_eq!(service.list().unwrap().len(), 1);
    }

    #[test]
    fn list_orders_created_at_desc_id_desc_and_limits_100() {
        let (_temp, service) = setup();
        raw_insert(&service, "a", "A", 1, 10);
        raw_insert(&service, "b", "B", 2, 10);
        raw_insert(&service, "c", "C", 3, 20);
        raw_insert(&service, "d", "D", 4, 5);
        let listed = service.list().unwrap();
        let ids: Vec<&str> = listed.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["c", "b", "a", "d"]);
        assert_eq!(listed[0].name, "C");
        assert_eq!(listed[0].mime_type, "image/png");
        assert_eq!(listed[0].bytes, 3);
        let json = serde_json::to_value(&listed[0]).unwrap();
        assert_eq!(json["mimeType"], "image/png");
        assert!(json.get("mime_type").is_none());
        assert!(json.get("createdAt").is_none());

        for index in 0..101 {
            raw_insert(
                &service,
                &format!("id-{index:03}"),
                &format!("file-{index}.png"),
                1,
                100,
            );
        }
        let limited = service.list().unwrap();
        assert_eq!(limited.len(), 100);
        assert_eq!(limited[0].id, "id-100");
        assert_eq!(limited[99].id, "id-001");
        assert!(limited.iter().all(|item| item.id != "id-000"));
    }

    #[test]
    fn read_returns_bytes_and_missing_or_invalid_ids_are_not_found() {
        let (_temp, service) = setup();
        for id in ["", "missing", "' OR 1=1 --", &"0".repeat(36)] {
            assert_eq!(service.read(id).unwrap_err().code, "NOT_FOUND");
            assert_eq!(service.delete(id).unwrap_err().code, "NOT_FOUND");
        }
        let data = png_with(b"read-bytes");
        let asset = service.upload(&data, "read.png").unwrap();
        assert_eq!(service.read(&asset.id).unwrap(), data);
        let malformed = format!("{}x", asset.id);
        assert_eq!(service.read(&malformed).unwrap_err().code, "NOT_FOUND");
    }

    #[test]
    fn read_reports_missing_and_corrupted_blobs() {
        let (_temp, service) = setup();
        let data = png_with(b"integrity-check");
        let asset = service.upload(&data, "check.png").unwrap();
        let sha = sha256_hex(&data);
        let path = service.store.root.join(&sha[..2]).join(&sha);
        fs::remove_file(&path).unwrap();
        assert_eq!(service.read(&asset.id).unwrap_err().code, "BLOB_NOT_FOUND");
        fs::write(&path, b"bad").unwrap();
        assert_eq!(service.read(&asset.id).unwrap_err().code, "BLOB_INTEGRITY");
        let mut corrupt = data.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xff;
        fs::write(&path, &corrupt).unwrap();
        assert_eq!(service.read(&asset.id).unwrap_err().code, "BLOB_INTEGRITY");
    }

    #[test]
    fn delete_unreferenced_removes_row_and_collects_blob() {
        let (_temp, service) = setup();
        let data = png_with(b"gc-unique");
        let asset = service.upload(&data, "gc.png").unwrap();
        let sha = sha256_hex(&data);
        assert!(service.store.read(&sha).is_ok());
        service.delete(&asset.id).unwrap();
        assert_eq!(service.read(&asset.id).unwrap_err().code, "NOT_FOUND");
        assert!(service.list().unwrap().is_empty());
        assert_eq!(service.store.read(&sha).unwrap_err().code, "BLOB_NOT_FOUND");
    }

    #[test]
    fn delete_keeps_blobs_still_referenced_by_other_assets_or_revisions() {
        let (_temp, service) = setup();
        let shared = png_with(b"shared-assets");
        let first = service.upload(&shared, "one.png").unwrap();
        let second = service.upload(&shared, "two.png").unwrap();
        let shared_sha = sha256_hex(&shared);
        service.delete(&first.id).unwrap();
        assert_eq!(service.store.read(&shared_sha).unwrap(), shared);
        assert_eq!(service.read(&second.id).unwrap(), shared);
        service.delete(&second.id).unwrap();
        assert_eq!(
            service.store.read(&shared_sha).unwrap_err().code,
            "BLOB_NOT_FOUND"
        );

        let manifest_shared = png_with(b"shared-with-revision");
        let asset = service.upload(&manifest_shared, "m.png").unwrap();
        let sha = sha256_hex(&manifest_shared);
        let manifest = create_manifest(vec![ManifestFile {
            path: "assets/m.png".into(),
            sha256: sha.clone(),
            bytes: manifest_shared.len() as u64,
        }])
        .unwrap();
        insert_project_revision(&service.db, "p-manifest", "r-manifest", &manifest);
        service.delete(&asset.id).unwrap();
        assert_eq!(service.read(&asset.id).unwrap_err().code, "NOT_FOUND");
        assert_eq!(service.store.read(&sha).unwrap(), manifest_shared);
        assert_eq!(
            service
                .db
                .with(
                    |conn| Ok(conn.query_row("SELECT count(*) FROM assets", [], |row| row
                        .get::<_, i64>(0))?)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn delete_referenced_returns_asset_referenced_and_preserves_rows_and_blob() {
        let (_temp, service) = setup();
        let data = png_with(b"referenced");
        let asset = service.upload(&data, "ref.png").unwrap();
        let sha = sha256_hex(&data);
        let manifest = create_manifest(vec![ManifestFile {
            path: "assets/ref.png".into(),
            sha256: sha.clone(),
            bytes: data.len() as u64,
        }])
        .unwrap();
        insert_project_revision(&service.db, "p-ref", "r-ref", &manifest);
        attach_asset(&service.db, "r-ref", &asset.id, "assets/ref.png");

        let err = service.delete(&asset.id).unwrap_err();
        assert_eq!(err.code, "ASSET_REFERENCED");
        assert_eq!(err.message, "Asset is referenced by a revision");
        assert_eq!(service.read(&asset.id).unwrap(), data);
        assert_eq!(service.list().unwrap().len(), 1);
        assert_eq!(service.store.read(&sha).unwrap(), data);
        let links: i64 = service
            .db
            .with(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM revision_assets", [], |row| row.get(0))?)
            })
            .unwrap();
        assert_eq!(links, 1);
    }

    #[test]
    fn delete_holds_shared_db_guard_until_garbage_collection_finishes() {
        let (_temp, service) = setup();
        let data = png_with(b"guarded-gc");
        let asset = service.upload(&data, "guarded.png").unwrap();
        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder_db = service.db.clone();
        let holder = thread::spawn(move || {
            holder_db
                .with(|_| {
                    locked_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        locked_rx.recv().unwrap();

        let (done_tx, done_rx) = mpsc::channel();
        let deleter_service = service.clone();
        let id = asset.id.clone();
        let deleter = thread::spawn(move || {
            let result = deleter_service.delete(&id);
            done_tx.send(()).unwrap();
            result
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "delete must wait for the shared Db guard"
        );
        release_tx.send(()).unwrap();
        deleter.join().unwrap().unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        holder.join().unwrap();

        assert_eq!(service.read(&asset.id).unwrap_err().code, "NOT_FOUND");
        assert_eq!(
            service.store.read(&sha256_hex(&data)).unwrap_err().code,
            "BLOB_NOT_FOUND"
        );
    }

    #[test]
    fn concurrent_same_bytes_upload_and_delete_preserve_each_round() {
        let (_temp, service) = setup();
        let data = png_with(b"shared-race-bytes");
        let sha = sha256_hex(&data);
        let mut current = service.upload(&data, "seed.png").unwrap();
        for round in 0..200 {
            let barrier = Barrier::new(2);
            let deleter = service.clone();
            let old_id = current.id.clone();
            let name = format!("upload-{round}.png");
            let (deleted, uploaded) = thread::scope(|scope| {
                let barrier_ref = &barrier;
                let handle = scope.spawn(move || {
                    barrier_ref.wait();
                    deleter.delete(&old_id)
                });
                barrier.wait();
                let uploaded = service.upload(&data, &name);
                (handle.join().unwrap(), uploaded)
            });
            deleted.unwrap();
            current = uploaded.unwrap();
            // Whichever order serializes on the shared Db guard, publication
            // and garbage collection must leave the surviving row's blob intact.
            assert_eq!(service.read(&current.id).unwrap(), data, "round {round}");
            assert_eq!(service.store.read(&sha).unwrap(), data, "round {round}");
            assert_eq!(service.list().unwrap().len(), 1, "round {round}");
        }
    }

    #[test]
    fn woff_and_woff2_uploads_attach_to_revisions_and_delete_gcs_after_release() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("template");
        fs::create_dir_all(dir.join("assets")).unwrap();
        const HTML: &str = r#"<div data-composition-id="sample" data-width="1280" data-height="720" data-duration="5"></div>"#;
        let template: [(&str, &[u8]); 6] = [
            ("index.html", HTML.as_bytes()),
            ("styles.css", b"body{}"),
            ("animation.js", b"// start"),
            ("assets/mark.svg", b"<svg/>"),
            ("gsap.min.js", b"// runtime"),
            ("assets/tone.wav", b"\xff\0\x01"),
        ];
        for (path, bytes) in template {
            fs::write(dir.join(path), bytes).unwrap();
        }
        let db = Db::new(open_db(&temp.path().join("woff.sqlite")).unwrap());
        let store = BlobStore::new(temp.path().join("blobs")).unwrap();
        let assets = AssetService::new(db.clone(), store.clone());
        let projects_service = ProjectService::new(db, store.clone()).with_template_dir(dir);

        let woff = assets.upload(WOFF, "").unwrap();
        assert_eq!(woff.mime_type, "font/woff");
        assert_eq!(woff.name, "asset.woff");
        let woff2 = assets.upload(WOFF2, "").unwrap();
        assert_eq!(woff2.mime_type, "font/woff2");
        assert_eq!(woff2.name, "asset.woff2");
        assert!(crate::projects::asset_extensions(&woff.mime_type).contains(&".woff"));
        assert!(crate::projects::asset_extensions(&woff2.mime_type).contains(&".woff2"));

        let project = projects_service.create_project("Fonts").unwrap();
        let files = BTreeMap::from([("index.html".to_string(), HTML.to_string())]);
        let attachments = BTreeMap::from([
            ("fonts/a.woff".to_string(), woff.id.clone()),
            ("fonts/b.woff2".to_string(), woff2.id.clone()),
        ]);
        let revision = projects_service
            .create_revision(
                &project.id,
                &project.current_revision_id,
                files,
                attachments,
            )
            .unwrap();
        let detail = projects_service
            .get_revision(&project.id, &revision.id)
            .unwrap();
        assert_eq!(detail.assets.len(), 2);
        assert_eq!(
            assets.delete(&woff.id).unwrap_err().code,
            "ASSET_REFERENCED"
        );
        assert_eq!(
            assets.delete(&woff2.id).unwrap_err().code,
            "ASSET_REFERENCED"
        );

        projects_service.delete_project(&project.id).unwrap();
        let woff_sha = sha256_hex(WOFF);
        let woff2_sha = sha256_hex(WOFF2);
        assert_eq!(store.read(&woff_sha).unwrap(), WOFF);
        assert_eq!(store.read(&woff2_sha).unwrap(), WOFF2);
        assets.delete(&woff.id).unwrap();
        assert_eq!(store.read(&woff_sha).unwrap_err().code, "BLOB_NOT_FOUND");
        assert_eq!(store.read(&woff2_sha).unwrap(), WOFF2);
        assets.delete(&woff2.id).unwrap();
        assert_eq!(store.read(&woff2_sha).unwrap_err().code, "BLOB_NOT_FOUND");
    }
}
