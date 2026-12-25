use crate::contracts::manifest::{
    create_manifest, Manifest, MAX_BLOB_BYTES,
};
use crate::contracts::ContractError;
use crate::error::{AppError, AppResult};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Restrictive directory mode for blob storage (`0o750`).
#[cfg(unix)]
const DIR_MODE: u32 = 0o750;
#[cfg(not(unix))]
const DIR_MODE: u32 = 0;
/// Restrictive directory mode for materialized snapshots (`0o700`).
#[cfg(unix)]
const SNAPSHOT_DIR_MODE: u32 = 0o700;
#[cfg(not(unix))]
const SNAPSHOT_DIR_MODE: u32 = 0;
/// Read-only blob file mode (`0o440`).
#[cfg(unix)]
const FILE_MODE: u32 = 0o440;
#[cfg(not(unix))]
const FILE_MODE: u32 = 0;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    pub sha256: String,
    pub bytes: u64,
}

/// Content-addressed blob store equivalent of `BlobStore` in
/// `packages/storage/store.ts`. Blobs live at `<root>/<sha[..2]>/<sha>`.
#[derive(Clone, Debug)]
pub struct BlobStore {
    pub root: PathBuf,
}

impl BlobStore {
    /// Creates the store at `root`, creating the root directory (mode `0o750`
    /// on unix) when missing. Fails with `INTERNAL` when the root cannot be
    /// created/used or is a symlink/reparse point, so startup does not defer
    /// the failure to the first `put`/`materialize`.
    pub fn new(root: impl Into<PathBuf>) -> AppResult<Self> {
        let root = root.into();
        ensure_root(&root)?;
        Ok(Self { root })
    }

    /// Stores `bytes` and returns content-addressed reference. Deduplicates
    /// when the blob already exists.
    pub fn put(&self, bytes: &[u8]) -> AppResult<BlobRef> {
        if bytes.len() as u64 > MAX_BLOB_BYTES {
            return Err(AppError::new("BLOB_TOO_LARGE", "Blob too large"));
        }
        self.put_reader_limited(&mut Cursor::new(bytes), MAX_BLOB_BYTES, MAX_BLOB_BYTES)
    }

    /// Streams `reader` into the store. The effective limit is the smaller of
    /// `max_bytes` and the hard `MAX_BLOB_BYTES` cap.
    pub fn put_reader(&self, reader: &mut dyn Read, max_bytes: u64) -> AppResult<BlobRef> {
        self.put_reader_limited(reader, max_bytes, MAX_BLOB_BYTES)
    }

    /// Same as [`put_reader`](Self::put_reader) with an explicit hard cap, so
    /// tests can exercise the limit logic with small payloads.
    pub fn put_reader_limited(
        &self,
        reader: &mut dyn Read,
        max_bytes: u64,
        hard_cap: u64,
    ) -> AppResult<BlobRef> {
        let limit = max_bytes.min(hard_cap);
        ensure_root(&self.root)?;

        let pending = self.root.join(format!(".pending-{}", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(FILE_MODE);
        }

        let result = (|| -> AppResult<BlobRef> {
            let mut file = match options.open(&pending) {
                Ok(file) => file,
                Err(_) => return Err(internal_error()),
            };

            let mut hasher = Sha256::new();
            let mut total: u64 = 0;
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read = match read_retry(reader, &mut buffer) {
                    Ok(read) => read,
                    Err(_) => return Err(internal_error()),
                };
                if read == 0 {
                    break;
                }
                total += read as u64;
                if total > limit {
                    return Err(AppError::new("BLOB_TOO_LARGE", "Blob too large"));
                }
                hasher.update(&buffer[..read]);
                if write_all_retry(&mut file, &buffer[..read]).is_err() {
                    return Err(internal_error());
                }
            }
            if flush_retry(&mut file).is_err() || sync_retry(&file).is_err() {
                return Err(internal_error());
            }
            drop(file);

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if fs::set_permissions(&pending, fs::Permissions::from_mode(FILE_MODE)).is_err() {
                    return Err(internal_error());
                }
            }

            let sha256 = hex::encode(hasher.finalize());
            let shard = self.root.join(&sha256[..2]);
            match create_dir_exact(&shard, DIR_MODE) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    // Refuse a shard that is a symlink/reparse point (never follow).
                    if !is_real_dir(&shard) {
                        return Err(internal_error());
                    }
                }
                Err(_) => return Err(internal_error()),
            }
            let target = shard.join(&sha256);
            if !target.exists() {
                match fs::hard_link(&pending, &target) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(_) => {
                        // Filesystems without hard-link support: rename is atomic
                        // and a no-op overwrite for identical content-addressed data.
                        match fs::rename(&pending, &target) {
                            Ok(()) => {}
                            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(_) => return Err(internal_error()),
                        }
                    }
                }
            }
            #[cfg(unix)]
            {
                if let Ok(dir) = File::open(&shard) {
                    let _ = dir.sync_all();
                }
            }
            Ok(BlobRef { sha256, bytes: total })
        })();

        // Always remove the staged temp file; the final blob (if any) was
        // linked/renamed into place already.
        let _ = fs::remove_file(&pending);
        result
    }

    /// Reads the whole blob.
    pub fn read(&self, hash: &str) -> AppResult<Vec<u8>> {
        let path = self.blob_path(hash)?;
        let mut file = open_blob(&path)?;
        let mut bytes = Vec::new();
        if retry_io(|| file.read_to_end(&mut bytes)).is_err() {
            return Err(internal_error());
        }
        Ok(bytes)
    }

    /// Reads bytes `[start, end]` — `end` is **inclusive**, matching Node's
    /// `createReadStream({ start, end })` used by `BlobStore.open` in
    /// `packages/storage/store.ts`.
    ///
    /// - `start > end` is rejected (`INVALID_RANGE`), as in Node.
    /// - A `start` at or past EOF yields an empty vector.
    /// - An `end` past EOF is clamped to the last byte.
    pub fn read_range(&self, hash: &str, start: u64, end: u64) -> AppResult<Vec<u8>> {
        let path = self.blob_path(hash)?;
        if start > end {
            return Err(AppError::new("INVALID_RANGE", "Invalid range"));
        }
        let mut file = open_blob(&path)?;
        let len = match file.metadata() {
            Ok(meta) => meta.len(),
            Err(_) => return Err(internal_error()),
        };
        if start >= len {
            return Ok(Vec::new());
        }
        let available = len - start;
        let wanted = end.saturating_sub(start).saturating_add(1);
        let take = available.min(wanted);
        if retry_io(|| file.seek(SeekFrom::Start(start))).is_err() {
            return Err(internal_error());
        }
        let mut bytes = Vec::new();
        if read_to_end_retry(&mut file.take(take), &mut bytes).is_err() {
            return Err(internal_error());
        }
        Ok(bytes)
    }

    /// Returns the blob byte length.
    pub fn len(&self, hash: &str) -> AppResult<u64> {
        let path = self.blob_path(hash)?;
        // Opened without following symlinks so a replaced blob cannot be
        // measured through a link.
        let file = open_blob(&path)?;
        match file.metadata() {
            Ok(meta) => Ok(meta.len()),
            Err(_) => Err(internal_error()),
        }
    }

    /// Writes a manifest snapshot into `dir`, verifying the manifest digest
    /// and every blob's sha256/byte count while streaming. On any failure the
    /// target directory is removed. Existing files are never overwritten.
    pub fn materialize(&self, manifest: &Manifest, dir: &Path) -> AppResult<()> {
        let checked = create_manifest(manifest.files.clone()).map_err(map_contract_error)?;
        if checked.hash != manifest.hash {
            return Err(AppError::new("INVALID_MANIFEST", "Invalid manifest digest"));
        }
        match create_dir_exact(dir, SNAPSHOT_DIR_MODE) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AppError::new("TARGET_EXISTS", "Target directory already exists"));
            }
            Err(_) => return Err(internal_error()),
        }
        let result = self.materialize_files(&checked, dir).map(|()| {
            sync_tree_dirs(dir);
        });
        if result.is_err() {
            let _ = fs::remove_dir_all(dir);
        }
        result
    }

    fn materialize_files(&self, manifest: &Manifest, dir: &Path) -> AppResult<()> {
        for entry in &manifest.files {
            let parts: Vec<&str> = entry.path.split('/').collect();
            let mut parent = dir.to_path_buf();
            for part in &parts[..parts.len() - 1] {
                parent.push(part);
                match create_dir_exact(&parent, SNAPSHOT_DIR_MODE) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(internal_error()),
                }
            }
            let target = dir.join(&entry.path);
            self.materialize_file(entry, &target)?;
        }
        Ok(())
    }

    fn materialize_file(
        &self,
        entry: &crate::contracts::ManifestFile,
        target: &Path,
    ) -> AppResult<()> {
        let source_path = self.blob_path(&entry.sha256)?;
        let mut source = open_blob(&source_path)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Create writable; the read-only mode is applied only after the
            // bytes are verified and synced (filesystems enforcing mode at
            // write time would otherwise reject mid-write writes).
            options.mode(0o600);
        }
        let mut output = match options.open(target) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AppError::new("TARGET_EXISTS", "Target file already exists"));
            }
            Err(_) => return Err(internal_error()),
        };

        let mut hasher = Sha256::new();
        let mut written: u64 = 0;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = match read_retry(&mut source, &mut buffer) {
                Ok(read) => read,
                Err(_) => return Err(internal_error()),
            };
            if read == 0 {
                break;
            }
            written += read as u64;
            if written > entry.bytes {
                return Err(AppError::new("BLOB_INTEGRITY", "Blob size mismatch"));
            }
            hasher.update(&buffer[..read]);
            if write_all_retry(&mut output, &buffer[..read]).is_err() {
                return Err(internal_error());
            }
        }
        if flush_retry(&mut output).is_err() {
            return Err(internal_error());
        }
        if written != entry.bytes {
            return Err(AppError::new("BLOB_INTEGRITY", "Blob integrity mismatch"));
        }
        if hex::encode(hasher.finalize()) != entry.sha256 {
            return Err(AppError::new("BLOB_INTEGRITY", "Blob integrity mismatch"));
        }
        // Crash durability: sync the file contents before making it read-only.
        if sync_retry(&output).is_err() {
            return Err(internal_error());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::set_permissions(target, fs::Permissions::from_mode(FILE_MODE)).is_err() {
                return Err(internal_error());
            }
        }
        Ok(())
    }

    /// Deletes blob files whose SHA-256 is not in `referenced` and removes
    /// shard directories that become empty. Non-blob entries (including
    /// `.pending-*` temp files) are ignored. Returns the number of deleted
    /// blobs.
    pub fn gc(&self, referenced: &HashSet<String>) -> AppResult<usize> {
        // A missing root is a no-op without creating anything; a symlinked or
        // reparse-point root is refused before `read_dir` so it is never
        // traversed. `symlink_metadata` does not follow the link.
        match fs::symlink_metadata(&self.root) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(_) => return Err(internal_error()),
            Ok(_) => {}
        }
        if !is_real_dir(&self.root) {
            return Err(internal_error());
        }
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(_) => return Err(internal_error()),
        };
        let mut deleted = 0usize;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let shard_path = entry.path();
            let shard_name = match entry.file_name().into_string() {
                Ok(name) => name,
                Err(_) => continue,
            };
            // `file_type()` does not follow symlinks; a symlinked shard is skipped.
            let shard_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if !is_shard_name(&shard_name) || !is_real_dir_entry(&shard_path, &shard_type) {
                continue;
            }
            let mut remaining = 0usize;
            let children = match fs::read_dir(&shard_path) {
                Ok(children) => children,
                Err(_) => continue,
            };
            for child in children {
                let child = match child {
                    Ok(child) => child,
                    Err(_) => {
                        remaining += 1;
                        continue;
                    }
                };
                let child_path = child.path();
                let child_name = match child.file_name().into_string() {
                    Ok(name) => name,
                    Err(_) => {
                        remaining += 1;
                        continue;
                    }
                };
                let child_type = match child.file_type() {
                    Ok(file_type) => file_type,
                    Err(_) => {
                        remaining += 1;
                        continue;
                    }
                };
                // Only regular files with blob hash names are candidates; symlinks
                // and other entries are left untouched and keep the shard alive.
                if !child_type.is_file() || !is_blob_hash(&child_name) {
                    remaining += 1;
                    continue;
                }
                if referenced.contains(&child_name) {
                    remaining += 1;
                } else if fs::remove_file(&child_path).is_ok() {
                    deleted += 1;
                } else {
                    // e.g. Windows sharing violation on a blob open in preview/render,
                    // or a racing delete: skip it and keep sweeping later shards.
                    remaining += 1;
                }
            }
            if remaining == 0 {
                // Best-effort removal; another writer may have reused the shard.
                let _ = fs::remove_dir(&shard_path);
            }
        }
        Ok(deleted)
    }

    fn blob_path(&self, hash: &str) -> AppResult<PathBuf> {
        if !is_blob_hash(hash) {
            return Err(AppError::new("INVALID_BLOB", "Invalid blob hash"));
        }
        if !is_real_dir(&self.root) {
            return Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"));
        }
        Ok(self.root.join(&hash[..2]).join(hash))
    }
}

/// Collects every blob hash referenced by the database: all file sha256
/// values in every `revisions.manifest` JSON, every `assets.sha256`, and
/// `render_jobs.output_hash` for `state = 'succeeded'` (NULL skipped).
///
/// A malformed revision manifest JSON returns `INVALID_MANIFEST` rather than
/// being ignored, so GC never deletes blobs still referenced by an unreadable
/// manifest.
pub fn collect_referenced(conn: &Connection) -> AppResult<HashSet<String>> {
    fn db_error(_err: rusqlite::Error) -> AppError {
        AppError::new("INTERNAL", "Database error")
    }
    let mut referenced = HashSet::new();

    let mut revisions = conn
        .prepare("SELECT manifest FROM revisions")
        .map_err(db_error)?;
    let rows = revisions
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    for row in rows {
        let text = row.map_err(db_error)?;
        let manifest: Manifest = serde_json::from_str(&text)
            .map_err(|_| AppError::new("INVALID_MANIFEST", "Invalid revision manifest"))?;
        for file in manifest.files {
            referenced.insert(file.sha256);
        }
    }

    let mut assets = conn.prepare("SELECT sha256 FROM assets").map_err(db_error)?;
    let rows = assets
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    for row in rows {
        referenced.insert(row.map_err(db_error)?);
    }

    let mut jobs = conn
        .prepare("SELECT output_hash FROM render_jobs WHERE state = 'succeeded' AND output_hash IS NOT NULL")
        .map_err(db_error)?;
    let rows = jobs
        .query_map([], |row| row.get::<_, Option<String>>(0))
        .map_err(db_error)?;
    for row in rows {
        if let Some(hash) = row.map_err(db_error)? {
            referenced.insert(hash);
        }
    }

    Ok(referenced)
}

fn is_blob_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_shard_name(value: &str) -> bool {
    value.len() == 2
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Maps a `ContractError` to a stable `AppError` wire code.
fn map_contract_error(err: ContractError) -> AppError {
    match err {
        ContractError::BundleTooLarge => {
            AppError::new("BUNDLE_TOO_LARGE", "Bundle exceeds size limit")
        }
        ContractError::Invalid(message) => {
            let code = match message.as_str() {
                "Invalid path" => "INVALID_PATH",
                "Invalid blob hash" => "INVALID_BLOB",
                _ => "INVALID_MANIFEST",
            };
            AppError::new(code, &message)
        }
    }
}

fn internal_error() -> AppError {
    AppError::new("INTERNAL", "Storage error")
}

/// Ensures the blob root exists, is a real directory (not a symlink or
/// Windows reparse point) and is usable. Returns `AppResult` so startup
/// fails loudly when the root is unusable.
fn ensure_root(root: &Path) -> AppResult<()> {
    match fs::symlink_metadata(root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !is_real_dir(root) {
                return Err(internal_error());
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(DIR_MODE);
            }
            builder.create(root).map_err(|_| internal_error())?;
            if !is_real_dir(root) {
                return Err(internal_error());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(root, fs::Permissions::from_mode(DIR_MODE))
                    .map_err(|_| internal_error())?;
            }
            Ok(())
        }
        Err(_) => Err(internal_error()),
    }
}

/// True only for a real directory (not a symlink, and not a Windows reparse
/// point/junction). Uses `symlink_metadata`, which never follows links.
fn is_real_dir(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

/// Checks a `DirEntry` file type for a real directory. `file_type()` does not
/// follow symlinks, so a symlinked shard is rejected without stat'ing the
/// link target.
fn is_real_dir_entry(path: &Path, file_type: &fs::FileType) -> bool {
    if file_type.is_symlink() || !file_type.is_dir() {
        return false;
    }
    #[cfg(windows)]
    {
        if let Ok(meta) = fs::symlink_metadata(path) {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return false;
            }
        } else {
            return false;
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    true
}

/// Opens a blob for reading without following symlinks at the leaf
/// (`O_NOFOLLOW` on unix; `FILE_FLAG_OPEN_REPARSE_POINT` + reparse check on
/// Windows). A missing file or a symlinked leaf both report `BLOB_NOT_FOUND`
/// so callers cannot distinguish/traverse a link.
fn open_blob(path: &Path) -> AppResult<File> {
    // Refuse a symlinked/reparse shard directory above the leaf: `O_NOFOLLOW`
    // only covers the final path component.
    if let Some(parent) = path.parent() {
        if !is_real_dir(parent) {
            return Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"));
            }
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
                return Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"));
            }
            Err(_) => return Err(internal_error()),
        };
        Ok(file)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"));
            }
            Err(_) => return Err(internal_error()),
        };
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(_) => return Err(internal_error()),
        };
        let is_reparse = meta.file_attributes() & 0x0400 != 0;
        if !meta.is_file() || is_reparse {
            return Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"));
        }
        Ok(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        match File::open(path) {
            Ok(file) => Ok(file),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Err(AppError::new("BLOB_NOT_FOUND", "Blob not found"))
            }
            Err(_) => Err(internal_error()),
        }
    }
}

/// Retries an I/O closure while it returns `ErrorKind::Interrupted`.
fn retry_io<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// Reads bytes, retrying `ErrorKind::Interrupted` (a transient EINTR).
fn read_retry(reader: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buf) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// `Write::write_all` already retries `Interrupted` internally; this wrapper
/// only documents/centralises the retry policy (a partial write is completed
/// by `write_all`, never restarted from the caller).
fn write_all_retry(writer: &mut dyn Write, buf: &[u8]) -> io::Result<()> {
    writer.write_all(buf)
}

fn read_to_end_retry(reader: &mut dyn Read, buf: &mut Vec<u8>) -> io::Result<usize> {
    retry_io(|| reader.read_to_end(buf))
}

fn flush_retry(writer: &mut dyn Write) -> io::Result<()> {
    retry_io(|| writer.flush())
}

fn sync_retry(file: &File) -> io::Result<()> {
    retry_io(|| file.sync_all())
}

/// Best-effort fsync of every directory under `dir` (including `dir` itself)
/// so materialized files and their directory entries are crash-durable.
fn sync_tree_dirs(dir: &Path) {
    #[cfg(unix)]
    {
        fn visit(dir: &Path) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if is_real_dir(&path) {
                        visit(&path);
                    }
                }
            }
            if let Ok(handle) = File::open(dir) {
                let _ = handle.sync_all();
            }
        }
        visit(dir);
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// Creates a single directory with the exact mode on unix (ignoring umask).
fn create_dir_exact(path: &Path, mode: u32) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    builder.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{create_manifest, sha256_hex, Manifest, ManifestFile};
    use crate::db::open_db;
    use std::collections::HashSet;
    use std::io::{Cursor, Read};
    use std::path::{Path, PathBuf};

    const HELLO_SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn store() -> (tempfile::TempDir, BlobStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        (dir, store)
    }

    fn blob_path(store: &BlobStore, sha: &str) -> PathBuf {
        store.root.join(&sha[..2]).join(sha)
    }

    fn walk_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(root) else { return out };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk_files(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    fn pending_files(root: &Path) -> Vec<PathBuf> {
        walk_files(root)
            .into_iter()
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(".pending-"))
            .collect()
    }

    fn file_name_vec(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = walk_files(root)
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn make_symlink_file(original: &Path, link: &Path) {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(original, link).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(original, link).unwrap();
        }
    }

    fn make_symlink_dir(original: &Path, link: &Path) {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(original, link).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(original, link).unwrap();
        }
    }

    /// Brute-force a payload whose sha256 does not start with any of `avoid`.
    fn payload_with_other_prefix(avoid: &HashSet<String>, seed: &str) -> Vec<u8> {
        for i in 0u64.. {
            let data = format!("{seed}-{i}").into_bytes();
            let prefix = &sha256_hex(&data)[..2];
            if !avoid.contains(prefix) {
                return data;
            }
        }
        unreachable!()
    }

    #[test]
    fn new_creates_root_with_restrictive_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("nested").join("blobs");
        assert!(!root.exists());
        let store = BlobStore::new(root.clone()).unwrap();
        assert_eq!(store.root, root);
        assert!(root.is_dir(), "new must create the root directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o750);
        }
        // calling new again on an existing root is fine
        let again = BlobStore::new(root.clone()).unwrap();
        assert_eq!(again.root, root);
        assert!(root.is_dir());
    }

    #[test]
    fn new_is_fallible_and_refuses_unusable_or_symlinked_root() {
        let dir = tempfile::tempdir().unwrap();
        // a regular file where the root directory should be is an error, not silent
        let file_root = dir.path().join("not-a-dir");
        fs::write(&file_root, b"x").unwrap();
        let err = BlobStore::new(file_root.clone()).unwrap_err();
        assert_eq!(err.code, "INTERNAL");
        assert!(file_root.is_file());
        // a missing parent is created recursively by new
        let deep = dir.path().join("a").join("b").join("blobs");
        let ok = BlobStore::new(deep.clone()).unwrap();
        assert_eq!(ok.root, deep);
        assert!(deep.is_dir());
        #[cfg(unix)]
        {
            // a symlinked root is refused, never followed
            let target = dir.path().join("real-root");
            fs::create_dir(&target).unwrap();
            let link = dir.path().join("link-root");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let err = BlobStore::new(link).unwrap_err();
            assert_eq!(err.code, "INTERNAL");
        }
        // a symlinked root is refused on every platform
        #[cfg(not(unix))]
        {
            let target = dir.path().join("real-root");
            fs::create_dir(&target).unwrap();
            let link = dir.path().join("link-root");
            std::os::windows::fs::symlink_dir(&target, &link).unwrap();
            let err = BlobStore::new(link).unwrap_err();
            assert_eq!(err.code, "INTERNAL");
        }
    }

    #[test]
    fn reader_and_writer_retry_interrupted_errors() {
        /// Reader that returns `Interrupted` before each real chunk.
        struct InterruptingReader {
            data: Vec<u8>,
            pos: usize,
            interrupt_next: bool,
        }
        impl Read for InterruptingReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.interrupt_next {
                    self.interrupt_next = false;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "eintr"));
                }
                self.interrupt_next = true;
                let remaining = &self.data[self.pos..];
                if remaining.is_empty() {
                    return Ok(0);
                }
                let n = remaining.len().min(buf.len()).min(2);
                buf[..n].copy_from_slice(&remaining[..n]);
                self.pos += n;
                Ok(n)
            }
        }
        let (_dir, store) = store();
        let mut reader = InterruptingReader {
            data: b"interrupted-payload".to_vec(),
            pos: 0,
            interrupt_next: true,
        };
        let stored = store.put_reader_limited(&mut reader, 1024, 1024).unwrap();
        assert_eq!(stored.sha256, sha256_hex(b"interrupted-payload"));
        assert_eq!(stored.bytes, b"interrupted-payload".len() as u64);
        assert_eq!(store.read(&stored.sha256).unwrap(), b"interrupted-payload");
        assert!(pending_files(&store.root).is_empty());

        // materialize also survives a reader returning Interrupted
        let manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: stored.sha256.clone(),
            bytes: stored.bytes,
        }])
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("snap");
        store.materialize(&manifest, &snapshot).unwrap();
        assert_eq!(fs::read(snapshot.join("index.html")).unwrap(), b"interrupted-payload");
    }

    #[test]
    fn reads_and_len_refuse_symlinked_blobs_and_shards() {
        let (dir, store) = store();
        let r = store.put(b"hello").unwrap();
        let blob = blob_path(&store, &r.sha256);
        let shard = store.root.join(&r.sha256[..2]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&blob, fs::Permissions::from_mode(0o640)).unwrap();
        }
        // replace the blob leaf with a symlink to another file with the same bytes
        let outside = dir.path().join("outside.txt");
        fs::write(&outside, b"hello").unwrap();
        let _ = fs::remove_file(&blob);
        make_symlink_file(&outside, &blob);
        for err in [
            store.read(&r.sha256).unwrap_err(),
            store.read_range(&r.sha256, 0, 2).unwrap_err(),
            store.len(&r.sha256).unwrap_err(),
        ] {
            assert_eq!(err.code, "BLOB_NOT_FOUND", "symlinked leaf must be refused");
        }
        // materialize refuses the symlinked source blob too and removes the target dir
        let manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: r.sha256.clone(),
            bytes: 5,
        }])
        .unwrap();
        let target = dir.path().join("symlink-snap");
        assert_eq!(store.materialize(&manifest, &target).unwrap_err().code, "BLOB_NOT_FOUND");
        assert!(!target.exists());

        // now replace the whole shard directory with a symlink to the outside directory
        let outside_dir = dir.path().join("outside-shard");
        fs::create_dir(&outside_dir).unwrap();
        let outside_blob = outside_dir.join(&r.sha256);
        fs::write(&outside_blob, b"hello").unwrap();
        let real_shard = dir.path().join("real-shard");
        fs::rename(&shard, &real_shard).unwrap();
        make_symlink_dir(&outside_dir, &shard);
        for err in [
            store.read(&r.sha256).unwrap_err(),
            store.read_range(&r.sha256, 0, 2).unwrap_err(),
            store.len(&r.sha256).unwrap_err(),
        ] {
            assert_eq!(err.code, "BLOB_NOT_FOUND", "symlinked shard must be refused");
        }
        let target2 = dir.path().join("symlink-shard-snap");
        assert_eq!(store.materialize(&manifest, &target2).unwrap_err().code, "BLOB_NOT_FOUND");
        assert!(!target2.exists());
    }

    #[test]
    fn gc_skips_errors_on_individual_entries_and_follows_no_symlinks() {
        let (_dir, store) = store();
        let keep = store.put(b"keep").unwrap();
        let drop_ref = store.put(&payload_with_other_prefix(
            &[keep.sha256[..2].to_string()].into_iter().collect(),
            "gc-drop",
        ))
        .unwrap();
        let drop_shard = store.root.join(&drop_ref.sha256[..2]);
        assert_ne!(keep.sha256[..2], drop_ref.sha256[..2]);

        // a shard that is a symlink to an outside directory must not be traversed or deleted
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_blob = outside_dir.path().join("a".repeat(64));
        fs::write(&outside_blob, b"outside").unwrap();
        let linked_shard = store.root.join("aa");
        if !linked_shard.exists() {
            make_symlink_dir(outside_dir.path(), &linked_shard);
        }
        // a blob entry inside a shard that is a symlink must not be followed by gc
        let inside_shard_link = drop_shard.join("b".repeat(64));
        let outside_file = outside_dir.path().join("f.txt");
        fs::write(&outside_file, b"outside-file").unwrap();
        make_symlink_file(&outside_file, &inside_shard_link);

        let mut referenced = HashSet::new();
        referenced.insert(keep.sha256.clone());
        let deleted = store.gc(&referenced).unwrap();
        // the real unreferenced blob is deleted; symlinks are ignored
        assert_eq!(deleted, 1);
        assert!(!blob_path(&store, &drop_ref.sha256).exists());
        assert!(blob_path(&store, &keep.sha256).is_file());
        assert!(linked_shard.symlink_metadata().is_ok(), "symlink shard untouched");
        assert!(outside_blob.is_file(), "outside dir not traversed");
        assert!(outside_file.is_file(), "outside file not followed");
        assert!(inside_shard_link.symlink_metadata().is_ok(), "symlink blob entry untouched");
        assert!(drop_shard.is_dir(), "shard with a symlink entry is not removed");
    }

    /// A per-entry delete failure (e.g. Windows sharing violation on an open
    /// blob, simulated here with a read-only shard directory on unix) must not
    /// abort the sweep: later shards are still collected and gc returns Ok.
    #[cfg(unix)]
    #[test]
    fn gc_continues_after_a_per_entry_delete_error() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, store) = store();
        // pick three payloads with distinct shard prefixes
        let mut avoid = HashSet::new();
        let locked = store.put(&payload_with_other_prefix(&avoid, "gc-locked")).unwrap();
        avoid.insert(locked.sha256[..2].to_string());
        let victim = store.put(&payload_with_other_prefix(&avoid, "gc-victim")).unwrap();
        avoid.insert(victim.sha256[..2].to_string());
        let unreadable_prefix = victim.sha256[..2].to_string();
        assert_ne!(locked.sha256[..2], victim.sha256[..2]);

        let locked_shard = store.root.join(&locked.sha256[..2]);
        fs::set_permissions(&locked_shard, fs::Permissions::from_mode(0o500)).unwrap();

        let deleted = store.gc(&HashSet::new()).unwrap();
        // restore perms so tempdir cleanup succeeds
        fs::set_permissions(&locked_shard, fs::Permissions::from_mode(0o750)).unwrap();

        // the unreadable shard's blob could not be deleted, but the other shard was
        assert_eq!(deleted, 1);
        assert!(blob_path(&store, &locked.sha256).is_file());
        assert!(!blob_path(&store, &victim.sha256).exists());
        assert!(!store.root.join(&unreadable_prefix).exists());
    }

    #[cfg(unix)]
    #[test]
    fn materialize_applies_read_only_mode_only_after_syncing() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, store) = store();
        let r = store.put(b"durable").unwrap();
        let manifest = create_manifest(vec![ManifestFile {
            path: "a/index.html".into(),
            sha256: r.sha256.clone(),
            bytes: r.bytes,
        }])
        .unwrap();
        let snapshot = dir.path().join("snap");
        store.materialize(&manifest, &snapshot).unwrap();
        let file = snapshot.join("a").join("index.html");
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o440);
        assert_eq!(fs::read(&file).unwrap(), b"durable");
        // no leftover temp/partial files
        assert_eq!(
            walk_files(&snapshot)
                .into_iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["index.html".to_string()]
        );
        // opening the materialized file read-only succeeds
        let mut opened = File::open(&file).unwrap();
        let mut buf = Vec::new();
        opened.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"durable");
    }

    #[test]
    fn put_hello_is_content_addressed_and_deduplicates() {
        let (dir, store) = store();
        let first = store.put(b"hello").unwrap();
        assert_eq!(first.sha256, HELLO_SHA);
        assert_eq!(first.bytes, 5);
        let path = blob_path(&store, HELLO_SHA);
        assert_eq!(path, dir.path().join("blobs").join("2c").join(HELLO_SHA));
        assert!(path.is_file());
        assert_eq!(fs::read(&path).unwrap(), b"hello");
        assert_eq!(store.read(HELLO_SHA).unwrap(), b"hello");
        assert_eq!(store.len(HELLO_SHA).unwrap(), 5);
        assert!(pending_files(&store.root).is_empty());

        #[cfg(unix)]
        let inode_before = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&path).unwrap().ino()
        };
        let second = store.put(b"hello").unwrap();
        assert_eq!(second, first);
        // dedupe: the existing blob file is kept (same inode on unix) and only one file exists
        assert_eq!(file_name_vec(&store.root), vec![HELLO_SHA.to_string()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            assert_eq!(fs::metadata(&path).unwrap().ino(), inode_before);
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o440);
            let shard_mode = fs::metadata(store.root.join("2c")).unwrap().permissions().mode() & 0o777;
            assert_eq!(shard_mode, 0o750);
        }
        assert!(pending_files(&store.root).is_empty());
    }

    #[test]
    fn put_empty_blob_is_allowed() {
        let (_dir, store) = store();
        let reference = store.put(b"").unwrap();
        assert_eq!(
            reference.sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(reference.bytes, 0);
        assert_eq!(store.read(&reference.sha256).unwrap(), Vec::<u8>::new());
        assert_eq!(store.len(&reference.sha256).unwrap(), 0);
        assert_eq!(store.read_range(&reference.sha256, 0, 0).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn invalid_hash_is_rejected_with_invalid_blob_code() {
        let (dir, store) = store();
        let uppercase_valid = HELLO_SHA.to_uppercase();
        let bad_hashes: Vec<String> = vec![
            "../x".to_string(),
            "".to_string(),
            "hello".to_string(),
            uppercase_valid,
            "g".repeat(64),
            "0".repeat(63),
            format!("{HELLO_SHA}0"),
        ];
        for hash in bad_hashes {
            for err in [
                store.read(&hash).unwrap_err(),
                store.len(&hash).unwrap_err(),
                store.read_range(&hash, 0, 4).unwrap_err(),
            ] {
                assert_eq!(err.code, "INVALID_BLOB", "hash: {hash}");
                assert_eq!(err.message, "Invalid blob hash");
            }
        }
        // nothing was created outside the root
        assert_eq!(walk_files(dir.path()).len(), 0);
    }

    #[test]
    fn missing_blob_reports_blob_not_found() {
        let (_dir, store) = store();
        let missing = "a".repeat(64);
        assert_eq!(store.read(&missing).unwrap_err().code, "BLOB_NOT_FOUND");
        assert_eq!(store.len(&missing).unwrap_err().code, "BLOB_NOT_FOUND");
        assert_eq!(store.read_range(&missing, 0, 1).unwrap_err().code, "BLOB_NOT_FOUND");
    }

    #[test]
    fn put_reader_enforces_max_bytes_and_leaves_no_temp_files() {
        let (_dir, store) = store();

        // caller-supplied cap is the effective limit even though MAX_BLOB_BYTES is the hard cap
        let err = store.put_reader(&mut Cursor::new(b"hello"), 4).unwrap_err();
        assert_eq!(err.code, "BLOB_TOO_LARGE");
        assert!(pending_files(&store.root).is_empty());
        assert!(file_name_vec(&store.root).is_empty());

        // hard cap smaller than max_bytes also applies (min of the two)
        let err = store
            .put_reader_limited(&mut Cursor::new(b"hello"), 100, 4)
            .unwrap_err();
        assert_eq!(err.code, "BLOB_TOO_LARGE");
        assert!(pending_files(&store.root).is_empty());
        assert!(file_name_vec(&store.root).is_empty());

        // max_bytes smaller than hard cap applies
        let err = store
            .put_reader_limited(&mut Cursor::new(b"hello"), 4, 100)
            .unwrap_err();
        assert_eq!(err.code, "BLOB_TOO_LARGE");
        assert!(pending_files(&store.root).is_empty());
        assert!(file_name_vec(&store.root).is_empty());

        // exact limit is accepted
        let ok = store.put_reader(&mut Cursor::new(b"hello"), 5).unwrap();
        assert_eq!(ok.sha256, HELLO_SHA);
        assert_eq!(ok.bytes, 5);

        // an empty reader is accepted even with a zero cap
        let empty = store.put_reader(&mut Cursor::new(b""), 0).unwrap();
        assert_eq!(empty.bytes, 0);

        // large max_bytes is clamped by the hard cap constant, small input unaffected
        let small = store
            .put_reader(&mut Cursor::new(b"small"), u64::MAX)
            .unwrap();
        assert_eq!(small.bytes, 5);

        // streaming stops early instead of consuming the whole oversized input
        struct CountingReader {
            data: Vec<u8>,
            pos: usize,
            reads: usize,
        }
        impl Read for CountingReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                let remaining = self.data.len() - self.pos;
                if remaining == 0 {
                    return Ok(0);
                }
                let n = remaining.min(buf.len()).min(1024);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        let mut reader = CountingReader {
            data: vec![b'x'; 1_000_000],
            pos: 0,
            reads: 0,
        };
        let err = store
            .put_reader_limited(&mut reader, 100, 100)
            .unwrap_err();
        assert_eq!(err.code, "BLOB_TOO_LARGE");
        assert!(reader.pos < reader.data.len(), "reader must stop at the cap");
        assert!(reader.reads < 100, "must not consume the whole input");
        assert!(pending_files(&store.root).is_empty());
    }

    #[test]
    fn read_range_uses_inclusive_end_semantics() {
        let (_dir, store) = store();
        let r = store.put(b"hello world").unwrap();
        let h = &r.sha256;
        // Node createReadStream({start, end}) treats `end` as inclusive.
        assert_eq!(store.read_range(h, 0, 4).unwrap(), b"hello");
        assert_eq!(store.read_range(h, 0, 0).unwrap(), b"h");
        assert_eq!(store.read_range(h, 6, 100).unwrap(), b"world");
        assert_eq!(store.read_range(h, 0, 100).unwrap(), b"hello world");
        assert_eq!(store.read_range(h, 0, 10).unwrap(), b"hello world");
        assert_eq!(store.read_range(h, 6, 6).unwrap(), b"w");
        assert_eq!(store.read_range(h, 10, 10).unwrap(), b"d");
        // start at or past EOF yields an empty slice, as in Node
        assert_eq!(store.read_range(h, 11, 11).unwrap(), Vec::<u8>::new());
        assert_eq!(store.read_range(h, 11, 20).unwrap(), Vec::<u8>::new());
        assert_eq!(store.read_range(h, 12, 20).unwrap(), Vec::<u8>::new());
        // start > end is rejected (Node throws ERR_OUT_OF_RANGE)
        let err = store.read_range(h, 5, 3).unwrap_err();
        assert_eq!(err.code, "INVALID_RANGE");
    }

    #[test]
    fn materialize_writes_verified_files_with_restrictive_modes() {
        let (dir, store) = store();
        let html = b"<h1>Hello</h1>";
        let svg = b"<svg></svg>";
        let html_ref = store.put(html).unwrap();
        let svg_ref = store.put(svg).unwrap();
        let manifest = create_manifest(vec![
            ManifestFile {
                path: "index.html".into(),
                sha256: html_ref.sha256.clone(),
                bytes: html_ref.bytes,
            },
            ManifestFile {
                path: "assets/mark.svg".into(),
                sha256: svg_ref.sha256.clone(),
                bytes: svg_ref.bytes,
            },
        ])
        .unwrap();
        let snapshot = dir.path().join("snapshot");
        store.materialize(&manifest, &snapshot).unwrap();
        assert_eq!(fs::read(snapshot.join("index.html")).unwrap(), html);
        assert_eq!(fs::read(snapshot.join("assets").join("mark.svg")).unwrap(), svg);
        assert!(pending_files(&store.root).is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode_of = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode_of(&snapshot.join("index.html")), 0o440);
            assert_eq!(mode_of(&snapshot.join("assets").join("mark.svg")), 0o440);
            assert_eq!(mode_of(&snapshot), 0o700);
            assert_eq!(mode_of(&snapshot.join("assets")), 0o700);
        }
    }

    #[test]
    fn materialize_rejects_bad_manifest_hash_and_unsafe_paths_before_writing() {
        let (dir, store) = store();
        let r = store.put(b"hello").unwrap();
        let good = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: r.sha256.clone(),
            bytes: r.bytes,
        }])
        .unwrap();

        let mut tampered = good.clone();
        tampered.hash = "0".repeat(64);
        let bad_dir = dir.path().join("bad-hash");
        let err = store.materialize(&tampered, &bad_dir).unwrap_err();
        assert_eq!(err.code, "INVALID_MANIFEST");
        assert_eq!(err.message, "Invalid manifest digest");
        assert!(!bad_dir.exists());

        for (name, path) in [("dotdot", "../x"), ("absolute", "/a"), ("backslash", "a\\b")] {
            let manifest = Manifest {
                hash: "0".repeat(64),
                files: vec![ManifestFile {
                    path: path.into(),
                    sha256: r.sha256.clone(),
                    bytes: r.bytes,
                }],
            };
            let target = dir.path().join(format!("unsafe-{name}"));
            let err = store.materialize(&manifest, &target).unwrap_err();
            assert_eq!(err.code, "INVALID_PATH", "path: {path}");
            assert_eq!(err.message, "Invalid path");
            assert!(!target.exists(), "directory must not be created for {path}");
        }
    }

    #[test]
    fn materialize_corrupt_or_missing_blob_fails_and_removes_the_directory() {
        let (dir, store) = store();

        // integrity mismatch: first file valid (in a nested dir), second corrupt
        let good_ref = store.put(b"fine").unwrap();
        let r = store.put(b"hello").unwrap();
        let manifest = create_manifest(vec![
            ManifestFile {
                path: "index.html".into(),
                sha256: good_ref.sha256.clone(),
                bytes: good_ref.bytes,
            },
            ManifestFile {
                path: "assets/sub/bad.txt".into(),
                sha256: r.sha256.clone(),
                bytes: 5,
            },
        ])
        .unwrap();
        let blob = blob_path(&store, &r.sha256);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&blob, fs::Permissions::from_mode(0o640)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let mut perms = fs::metadata(&blob).unwrap().permissions();
            perms.set_readonly(false);
            fs::set_permissions(&blob, perms).unwrap();
        }
        fs::write(&blob, b"jello").unwrap();
        let target = dir.path().join("corrupt");
        let err = store.materialize(&manifest, &target).unwrap_err();
        assert_eq!(err.code, "BLOB_INTEGRITY");
        assert_eq!(err.message, "Blob integrity mismatch");
        assert!(!target.exists(), "target directory must be removed on failure");

        // size mismatch: blob longer than the manifest declares
        let declared = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: r.sha256.clone(),
            bytes: 4,
        }])
        .unwrap();
        let target2 = dir.path().join("resize");
        let err = store.materialize(&declared, &target2).unwrap_err();
        assert_eq!(err.code, "BLOB_INTEGRITY");
        assert_eq!(err.message, "Blob size mismatch");
        assert!(!target2.exists());

        // missing blob
        let missing_manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: "b".repeat(64),
            bytes: 3,
        }])
        .unwrap();
        let target3 = dir.path().join("missing");
        let err = store.materialize(&missing_manifest, &target3).unwrap_err();
        assert_eq!(err.code, "BLOB_NOT_FOUND");
        assert!(!target3.exists());
    }

    #[test]
    fn materialize_does_not_overwrite_existing_directory_or_files() {
        let (dir, store) = store();
        let r = store.put(b"new").unwrap();
        let manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: r.sha256.clone(),
            bytes: r.bytes,
        }])
        .unwrap();
        let existing = dir.path().join("existing");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("index.html"), b"old").unwrap();
        let err = store.materialize(&manifest, &existing).unwrap_err();
        assert_eq!(err.code, "TARGET_EXISTS");
        assert_eq!(fs::read(existing.join("index.html")).unwrap(), b"old");
    }

    fn insert_render_job(conn: &Connection, id: &str, state: &str, output_hash: Option<&str>) {
        conn.execute(
            "INSERT INTO render_jobs (id, project_id, revision_id, idempotency_key, request_hash, parameters, state, output_hash, created_at, updated_at) \
             VALUES (?1, 'p1', 'r1', ?1, 'hash', '{}', ?2, ?3, 1, 1)",
            rusqlite::params![id, state, output_hash],
        )
        .unwrap();
    }

    #[test]
    fn collect_referenced_unions_revisions_assets_and_succeeded_render_outputs() {
        let (dir, store) = store();
        let rev_html = store.put(b"<h1>rev</h1>").unwrap();
        let rev_svg = store.put(b"<svg/>").unwrap();
        let asset = store.put(b"asset-bytes").unwrap();
        let output = store.put(b"video-bytes").unwrap();
        let failed_output = store.put(b"failed-video").unwrap();
        let cancelled_output = store.put(b"cancelled-video").unwrap();

        let manifest = create_manifest(vec![
            ManifestFile {
                path: "index.html".into(),
                sha256: rev_html.sha256.clone(),
                bytes: rev_html.bytes,
            },
            ManifestFile {
                path: "assets/mark.svg".into(),
                sha256: rev_svg.sha256.clone(),
                bytes: rev_svg.bytes,
            },
        ])
        .unwrap();

        let conn = open_db(&dir.path().join("ponta-studio.sqlite")).unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p1', 'Demo', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO revisions (id, project_id, parent_id, manifest, source, created_at) \
             VALUES ('r1', 'p1', NULL, ?1, 'template', 2)",
            rusqlite::params![serde_json::to_string(&manifest).unwrap()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO assets (id, name, mime_type, sha256, bytes, created_at) \
             VALUES ('a1', 'a.svg', 'image/svg+xml', ?1, ?2, 3)",
            rusqlite::params![asset.sha256, asset.bytes as i64],
        )
        .unwrap();
        insert_render_job(&conn, "j-succeeded", "succeeded", Some(&output.sha256));
        insert_render_job(&conn, "j-succeeded-null", "succeeded", None);
        insert_render_job(&conn, "j-failed", "failed", Some(&failed_output.sha256));
        insert_render_job(&conn, "j-cancelled", "cancelled", Some(&cancelled_output.sha256));
        insert_render_job(&conn, "j-running", "running", Some(&failed_output.sha256));

        let referenced = collect_referenced(&conn).unwrap();
        let expected: HashSet<String> = [
            rev_html.sha256.clone(),
            rev_svg.sha256.clone(),
            asset.sha256.clone(),
            output.sha256.clone(),
        ]
        .into_iter()
        .collect();
        assert_eq!(referenced, expected);
        assert!(!referenced.contains(&failed_output.sha256));
        assert!(!referenced.contains(&cancelled_output.sha256));
    }

    #[test]
    fn collect_referenced_rejects_malformed_revision_manifest() {
        let (dir, _store) = store();
        let conn = open_db(&dir.path().join("ponta-studio.sqlite")).unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p1', 'Demo', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO revisions (id, project_id, manifest, source, created_at) \
             VALUES ('r1', 'p1', 'not-json', 'template', 2)",
            [],
        )
        .unwrap();
        let err = collect_referenced(&conn).unwrap_err();
        assert_eq!(err.code, "INVALID_MANIFEST");
    }

    #[test]
    fn collect_referenced_empty_db_is_empty() {
        let (dir, _store) = store();
        let conn = open_db(&dir.path().join("ponta-studio.sqlite")).unwrap();
        assert!(collect_referenced(&conn).unwrap().is_empty());
    }

    #[test]
    fn gc_deletes_only_unreferenced_blobs_and_empty_shard_dirs() {
        let (dir, store) = store();
        let keep1 = store.put(b"keep-one").unwrap();
        let keep2 = store.put(b"keep-two").unwrap();
        let mut avoid: HashSet<String> = [keep1.sha256[..2].to_string(), keep2.sha256[..2].to_string()]
            .into_iter()
            .collect();
        let drop1 = store.put(&payload_with_other_prefix(&avoid, "drop-one")).unwrap();
        avoid.insert(drop1.sha256[..2].to_string());
        let drop2 = store.put(&payload_with_other_prefix(&avoid, "drop-two")).unwrap();
        let drop2_prefix = drop2.sha256[..2].to_string();
        assert_ne!(drop1.sha256[..2], drop2.sha256[..2]);

        // stray non-blob entries are ignored by gc
        let stray_root = store.root.join(".pending-root");
        fs::write(&stray_root, b"stray").unwrap();
        let stray_in_shard = store.root.join(&keep1.sha256[..2]).join("notes.txt");
        fs::write(&stray_in_shard, b"notes").unwrap();
        // an empty shard directory is removed even though it holds no blobs
        let empty_shard = store.root.join("ff");
        fs::create_dir(&empty_shard).unwrap();

        let referenced: HashSet<String> = [keep1.sha256.clone(), keep2.sha256.clone()]
            .into_iter()
            .collect();
        let deleted = store.gc(&referenced).unwrap();
        assert_eq!(deleted, 2);
        assert!(blob_path(&store, &keep1.sha256).is_file());
        assert!(blob_path(&store, &keep2.sha256).is_file());
        assert!(!blob_path(&store, &drop1.sha256).exists());
        assert!(!blob_path(&store, &drop2.sha256).exists());
        assert!(!store.root.join(&drop1.sha256[..2]).exists(), "empty shard must be removed");
        assert!(!store.root.join(&drop2_prefix).exists(), "empty shard must be removed");
        assert!(!empty_shard.exists(), "pre-existing empty shard must be removed");
        assert!(store.root.join(&keep1.sha256[..2]).is_dir(), "non-empty shard kept");
        assert!(store.root.join(&keep2.sha256[..2]).is_dir(), "non-empty shard kept");
        assert!(stray_root.is_file(), "non-blob root entry is ignored");
        assert!(stray_in_shard.is_file(), "non-blob shard entry is ignored");

        // second gc with the same references deletes nothing
        assert_eq!(store.gc(&referenced).unwrap(), 0);
        let _ = dir;
    }

    #[test]
    fn gc_with_no_references_removes_all_blobs_and_shards() {
        let (_dir, store) = store();
        let ones = [store.put(b"one").unwrap(), store.put(b"two").unwrap()];
        let deleted = store.gc(&HashSet::new()).unwrap();
        assert_eq!(deleted, 2);
        assert!(walk_files(&store.root).is_empty());
        let remaining_dirs: Vec<_> = fs::read_dir(&store.root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_dir())
            .collect();
        assert!(remaining_dirs.is_empty(), "all shard dirs should be removed");
        for one in ones {
            assert!(!blob_path(&store, &one.sha256).exists());
        }
    }

    /// A root swapped for a symlink/reparse point after construction must
    /// never be traversed by gc, even via the public `root` field.
    #[test]
    fn gc_refuses_a_symlinked_root_and_leaves_external_fixture_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("blobs");
        let store = BlobStore::new(&root).unwrap();
        let _ = store.put(b"local").unwrap();

        // External fixture that looks like a valid blob store: a valid shard
        // dir holding an unreferenced 64-hex-named blob file.
        let fixture = tempfile::tempdir().unwrap();
        let external_sha = "ab".repeat(32); // 64 hex chars
        let external_shard = fixture.path().join(&external_sha[..2]);
        fs::create_dir(&external_shard).unwrap();
        let external_blob = external_shard.join(&external_sha);
        fs::write(&external_blob, b"external-bytes").unwrap();
        let external_next_shard = fixture.path().join("cd");
        fs::create_dir(&external_next_shard).unwrap();
        let external_next_blob = external_next_shard.join("cd".repeat(32));
        fs::write(&external_next_blob, b"more-external").unwrap();

        // Replace the store root with a symlink to the fixture.
        fs::remove_dir_all(&root).unwrap();
        make_symlink_dir(fixture.path(), &root);
        assert!(fs::symlink_metadata(&root).unwrap().file_type().is_symlink());

        let err = store.gc(&HashSet::new()).unwrap_err();
        assert_eq!(err.code, "INTERNAL", "symlinked root must be rejected");
        assert_eq!(err.message, "Storage error");
        assert!(external_blob.is_file(), "external fixture blob must be untouched");
        assert!(external_next_blob.is_file(), "external fixture shard untouched");
        assert_eq!(fs::read(&external_blob).unwrap(), b"external-bytes");
        assert!(external_shard.is_dir());
        assert!(external_next_shard.is_dir());
        assert!(fs::symlink_metadata(&root).unwrap().file_type().is_symlink());

        // gc never creates a missing root either
        let missing_root = dir.path().join("gone-blobs");
        let missing_store = BlobStore { root: missing_root.clone() };
        assert_eq!(missing_store.gc(&HashSet::new()).unwrap(), 0);
        assert!(!missing_root.exists(), "gc must not create the root");
    }
}
