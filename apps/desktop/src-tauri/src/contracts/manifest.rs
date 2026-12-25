use super::error::ContractError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Maximum size of a single blob in bytes (500 MiB), matching
/// `maxBlobBytes` in `packages/contracts/task.ts`.
pub const MAX_BLOB_BYTES: u64 = 524_288_000;

pub type ContractResult<T> = Result<T, ContractError>;

/// Maximum number of files in a manifest (`z.array(entrySchema).min(1).max(256)`).
const MAX_MANIFEST_FILES: usize = 256;
/// Maximum logical path length in characters (`z.string().max(240)`).
const MAX_PATH_LEN: usize = 240;
/// Maximum segment length: 1..=80 characters (`[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,79}`).
const MAX_SEGMENT_LEN: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub hash: String,
    pub files: Vec<ManifestFile>,
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

fn invalid(message: &str) -> ContractError {
    ContractError::Invalid(message.to_string())
}

fn is_checksum(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Windows reserved device names: `^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)` (case-insensitive).
fn is_reserved_segment(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    for name in ["con", "prn", "aux", "nul"] {
        if lower == name {
            return true;
        }
        if lower.starts_with(name) && lower.as_bytes().get(name.len()) == Some(&b'.') {
            return true;
        }
    }
    let bytes = lower.as_bytes();
    if bytes.len() >= 4 && (lower.starts_with("com") || lower.starts_with("lpt")) {
        let digit = bytes[3];
        if (b'1'..=b'9').contains(&digit) && (bytes.len() == 4 || bytes[4] == b'.') {
            return true;
        }
    }
    false
}

/// `[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,79}`, not ending in `.`, not a Windows reserved name.
fn is_valid_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SEGMENT_LEN {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphanumeric() || first == b'_') {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'.' | b'-'))
    {
        return false;
    }
    if segment.ends_with('.') {
        return false;
    }
    !is_reserved_segment(segment)
}

/// Validates a logical manifest path. Mirrors `pathSchema` in
/// `packages/contracts/task.ts`: relative `/`-separated segments only.
pub fn validate_path(path: &str) -> ContractResult<()> {
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return Err(invalid("Invalid path"));
    }
    if !path.split('/').all(is_valid_segment) {
        return Err(invalid("Invalid path"));
    }
    Ok(())
}

/// Builds a canonical manifest: validates entries, sorts by byte order, rejects
/// case-insensitive duplicate paths, directory case collisions and file/dir
/// overlaps, and hashes the compact JSON of `[path, sha256, bytes]` tuples.
pub fn create_manifest(files: Vec<ManifestFile>) -> ContractResult<Manifest> {
    if files.is_empty() || files.len() > MAX_MANIFEST_FILES {
        return Err(invalid("Invalid manifest file count"));
    }
    for file in &files {
        validate_path(&file.path)?;
        if !is_checksum(&file.sha256) {
            return Err(invalid("Invalid blob hash"));
        }
        if file.bytes > MAX_BLOB_BYTES {
            return Err(invalid("Invalid blob size"));
        }
    }

    let mut entries = files;
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    let mut paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut directories: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for entry in &entries {
        let key = entry.path.to_ascii_lowercase();
        if paths.contains(&key) {
            return Err(invalid("Duplicate logical path"));
        }
        paths.insert(key);
        let parts: Vec<&str> = entry.path.split('/').collect();
        for index in 1..parts.len() {
            let dir = parts[..index].join("/");
            let folded = dir.to_ascii_lowercase();
            match directories.get(&folded) {
                Some(existing) if existing != &dir => {
                    return Err(invalid("Directory case collision"));
                }
                Some(_) => {}
                None => {
                    directories.insert(folded, dir);
                }
            }
        }
    }
    if directories.keys().any(|folded| paths.contains(folded)) {
        return Err(invalid("Logical path overlaps a directory"));
    }

    let canonical: Vec<(&str, &str, u64)> = entries
        .iter()
        .map(|file| (file.path.as_str(), file.sha256.as_str(), file.bytes))
        .collect();
    let json = serde_json::to_string(&canonical).map_err(|_| invalid("Invalid manifest"))?;
    Ok(Manifest {
        hash: sha256_hex(json.as_bytes()),
        files: entries,
    })
}

/// Rebuilds the manifest from its files and rejects a mismatched canonical hash.
pub fn verify_manifest(manifest: &Manifest) -> ContractResult<Manifest> {
    let checked = create_manifest(manifest.files.clone())?;
    if checked.hash != manifest.hash {
        return Err(invalid("Invalid manifest digest"));
    }
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_hello_matches_known_digest() {
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn sha256_hex_utf8_matches_node_digest() {
        // node -e "console.log(require('crypto').createHash('sha256').update(Buffer.from('héllo')).digest('hex'))"
        assert_eq!(
            sha256_hex("héllo".as_bytes()),
            "3c48591d8d098a4538f5e013dfcf406e948eac4d3277b10bf614e295d6068179"
        );
    }

    #[test]
    fn validate_path_accepts_safe_relative_paths() {
        for path in ["index.html", "assets/mark.svg", "a_b/c-1.js", "a/b/c/d.txt"] {
            assert!(validate_path(path).is_ok(), "expected valid: {path}");
        }
    }

    #[test]
    fn validate_path_rejects_unsafe_paths() {
        let too_long_segment = format!("{}.html", "a".repeat(76)); // 81 chars
        assert_eq!(too_long_segment.len(), 81);
        let too_long_path = format!("{}/{}/{}", "a".repeat(80), "b".repeat(80), "c".repeat(79)); // 241 chars
        assert_eq!(too_long_path.len(), 241);
        let max_path = format!("{}/{}/{}", "a".repeat(80), "b".repeat(80), "c".repeat(78)); // 240 chars
        assert_eq!(max_path.len(), 240);
        assert!(validate_path(&max_path).is_ok());
        for path in [
            "",
            "/a",
            "a/",
            "a//b",
            "../a",
            "a\\b",
            too_long_segment.as_str(),
            too_long_path.as_str(),
            "con.html",
            "CON",
            "nul",
            "com1.css",
            "lpt9",
            "a./b",
            "a b",
        ] {
            assert_eq!(
                validate_path(path),
                Err(ContractError::Invalid("Invalid path".to_string())),
                "expected invalid: {path}"
            );
        }
    }

    #[test]
    fn create_manifest_sorts_by_byte_order_and_hashes_compact_json() {
        let manifest = create_manifest(vec![
            ManifestFile { path: "a.html".into(), sha256: sha256_hex(b"a"), bytes: 1 },
            ManifestFile { path: "B.html".into(), sha256: sha256_hex(b"b"), bytes: 2 },
        ])
        .unwrap();
        assert_eq!(manifest.files[0].path, "B.html");
        assert_eq!(manifest.files[1].path, "a.html");
        assert_eq!(
            manifest.hash,
            sha256_hex(
                format!(
                    "[[\"B.html\",\"{}\",2],[\"a.html\",\"{}\",1]]",
                    sha256_hex(b"b"),
                    sha256_hex(b"a")
                )
                .as_bytes()
            )
        );
        let single = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: "0".repeat(64),
            bytes: 10,
        }])
        .unwrap();
        assert_eq!(
            single.hash,
            sha256_hex(format!("[[\"index.html\",\"{}\",10]]", "0".repeat(64)).as_bytes())
        );
    }

    #[test]
    fn create_manifest_rejects_duplicates_collisions_overlaps_and_bounds() {
        let file = |path: &str, data: &[u8]| ManifestFile {
            path: path.into(),
            sha256: sha256_hex(data),
            bytes: data.len() as u64,
        };
        assert!(matches!(create_manifest(vec![]), Err(ContractError::Invalid(_))));
        let many: Vec<ManifestFile> = (0..257)
            .map(|i| ManifestFile {
                path: format!("f{i}.txt"),
                sha256: sha256_hex(b"x"),
                bytes: 1,
            })
            .collect();
        assert!(matches!(create_manifest(many), Err(ContractError::Invalid(_))));
        // 256 entries is the maximum allowed
        let max: Vec<ManifestFile> = (0..256)
            .map(|i| ManifestFile {
                path: format!("f{i}.txt"),
                sha256: sha256_hex(b"x"),
                bytes: 1,
            })
            .collect();
        assert!(create_manifest(max).is_ok());
        assert!(create_manifest(vec![
            file("index.html", b"a"),
            file("INDEX.HTML", b"b"),
        ])
        .is_err());
        assert!(create_manifest(vec![
            ManifestFile { path: "A/x".into(), sha256: sha256_hex(b"a"), bytes: 1 },
            ManifestFile { path: "a/y".into(), sha256: sha256_hex(b"b"), bytes: 1 },
        ])
        .is_err());
        // same directory with same casing is fine
        assert!(create_manifest(vec![
            ManifestFile { path: "A/x".into(), sha256: sha256_hex(b"a"), bytes: 1 },
            ManifestFile { path: "A/y".into(), sha256: sha256_hex(b"b"), bytes: 1 },
        ])
        .is_ok());
        assert!(create_manifest(vec![file("a", b"a"), file("a/b", b"b")]).is_err());
        // path `a` file and `A/x` dir: the dir key folds to `a` which is in paths
        assert!(create_manifest(vec![
            ManifestFile { path: "a".into(), sha256: sha256_hex(b"a"), bytes: 1 },
            ManifestFile { path: "A/x".into(), sha256: sha256_hex(b"b"), bytes: 1 },
        ])
        .is_err());
        assert!(create_manifest(vec![ManifestFile {
            path: "big.bin".into(),
            sha256: "0".repeat(64),
            bytes: MAX_BLOB_BYTES + 1,
        }])
        .is_err());
        assert!(create_manifest(vec![ManifestFile {
            path: "big.bin".into(),
            sha256: "0".repeat(64),
            bytes: MAX_BLOB_BYTES,
        }])
        .is_ok());
        assert!(create_manifest(vec![ManifestFile {
            path: "bad.bin".into(),
            sha256: "A".repeat(64),
            bytes: 1,
        }])
        .is_err());
    }

    #[test]
    fn verify_manifest_rejects_hash_mismatch_and_accepts_matching() {
        let manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: sha256_hex(b"<h1>x</h1>"),
            bytes: 9,
        }])
        .unwrap();
        let checked = verify_manifest(&manifest).unwrap();
        assert_eq!(checked, manifest);
        let mut tampered = manifest.clone();
        tampered.hash = "0".repeat(64);
        assert!(matches!(verify_manifest(&tampered), Err(ContractError::Invalid(_))));
        // files that fail create_manifest are also rejected
        let bad = Manifest {
            hash: manifest.hash.clone(),
            files: vec![],
        };
        assert!(matches!(verify_manifest(&bad), Err(ContractError::Invalid(_))));
    }

    #[test]
    fn max_blob_bytes_value_matches_typescript() {
        assert_eq!(MAX_BLOB_BYTES, 524_288_000);
    }
}
