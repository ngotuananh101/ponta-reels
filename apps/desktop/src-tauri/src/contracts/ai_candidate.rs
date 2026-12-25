use super::error::ContractError;
use super::manifest::{create_manifest, sha256_hex, Manifest};
use super::source_policy::{
    build_source_manifest, is_editable_source, validate_source_text, MAX_SOURCE_BYTES,
};
use crate::error::{AppError, AppResult};
use crate::storage::BlobStore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceChange {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltCandidate {
    pub manifest: Manifest,
    pub changes: Vec<SourceChange>,
}

/// Reads the editable sources of a saved manifest from `store`. Mirrors
/// `readEditableSources` in `packages/contracts/ai-candidate.ts`, except that
/// exactly one leading UTF-8 BOM (`U+FEFF`) is stripped after the original
/// blob bytes have been verified against the manifest's byte count and sha256.
///
/// Errors:
/// - manifest invalid or hash mismatch → `INVALID_MANIFEST` ("Invalid saved manifest")
/// - editable bytes exceed `MAX_SOURCE_BYTES` → `BUNDLE_TOO_LARGE` ("Saved sources exceed size limit")
/// - blob length or sha256 mismatch → `BLOB_INTEGRITY` ("Invalid saved source bytes")
/// - invalid UTF-8 or invalid source text → `INVALID_SOURCE` ("Invalid source text")
/// - missing blob → `BLOB_NOT_FOUND` / other storage errors pass through
pub fn read_editable_sources(
    base: &Manifest,
    store: &BlobStore,
) -> AppResult<BTreeMap<String, String>> {
    let checked = create_manifest(base.files.clone()).map_err(|_| {
        AppError::new("INVALID_MANIFEST", "Invalid saved manifest")
    })?;
    if checked.hash != base.hash {
        return Err(AppError::new("INVALID_MANIFEST", "Invalid saved manifest"));
    }
    let editable: Vec<_> = checked
        .files
        .iter()
        .filter(|file| is_editable_source(&file.path))
        .collect();
    let editable_bytes = editable
        .iter()
        .fold(0u64, |size, file| size.saturating_add(file.bytes));
    if editable_bytes > MAX_SOURCE_BYTES {
        return Err(AppError::new(
            "BUNDLE_TOO_LARGE",
            "Saved sources exceed size limit",
        ));
    }
    let mut sources = BTreeMap::new();
    for file in editable {
        let bytes = store.read(&file.sha256)?;
        if bytes.len() as u64 != file.bytes || sha256_hex(&bytes) != file.sha256 {
            return Err(AppError::new(
                "BLOB_INTEGRITY",
                "Invalid saved source bytes",
            ));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| AppError::new("INVALID_SOURCE", "Invalid source text"))?;
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        validate_source_text(text)
            .map_err(|_| AppError::new("INVALID_SOURCE", "Invalid source text"))?;
        sources.insert(file.path.clone(), text.to_string());
    }
    Ok(sources)
}

/// Builds the candidate manifest and ordered change list for an AI delta.
/// Mirrors `buildAiCandidate` in `packages/contracts/ai-candidate.ts`: delta
/// keys are applied in sorted order, every key must be an editable source
/// path, unchanged values are skipped, `None` deletes, `Some(text)` sets a
/// validated source, and the candidate manifest combines the resulting
/// editable sources with the base's non-editable entries.
pub fn build_ai_candidate(
    base: &Manifest,
    sources: &BTreeMap<String, String>,
    delta: &BTreeMap<String, Option<String>>,
) -> Result<BuiltCandidate, ContractError> {
    let mut next = sources.clone();
    let mut changes = Vec::new();
    for (path, after) in delta {
        if !is_editable_source(path) {
            return Err(ContractError::invalid("Invalid editable source path"));
        }
        let before = next.get(path).cloned();
        if before.as_deref() == after.as_deref() {
            continue;
        }
        match after {
            None => {
                next.remove(path);
            }
            Some(text) => {
                validate_source_text(text)?;
                next.insert(path.clone(), text.clone());
            }
        }
        changes.push(SourceChange {
            path: path.clone(),
            before,
            after: after.clone(),
        });
    }
    let fixed = base
        .files
        .iter()
        .filter(|file| !is_editable_source(&file.path))
        .cloned()
        .collect();
    let manifest = build_source_manifest(&next, fixed)?;
    Ok(BuiltCandidate { manifest, changes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::manifest::{create_manifest, sha256_hex, ManifestFile};
    use crate::contracts::source_policy::MAX_SOURCE_BYTES;
    use std::fs;

    const HTML: &str = r#"<main data-composition-id="sample" data-width="1280" data-height="720" data-duration="5"><img src="assets/art.svg"><script src="gsap.min.js"></script><link href="style.css" rel="stylesheet"></main>"#;
    const STYLE: &str = "body { color: red }";
    const ROOT: &str = r#"<div data-composition-id="sample" data-width="1280" data-height="720" data-duration="5"></div>"#;

    struct Fixture {
        _dir: tempfile::TempDir,
        store: BlobStore,
        base: Manifest,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let files = [
            ("index.html", HTML),
            ("style.css", STYLE),
            ("gsap.min.js", "fixed"),
            ("assets/art.svg", "<svg/>"),
        ];
        let entries: Vec<ManifestFile> = files
            .iter()
            .map(|(path, text)| {
                let stored = store.put(text.as_bytes()).unwrap();
                ManifestFile {
                    path: (*path).to_string(),
                    sha256: stored.sha256,
                    bytes: stored.bytes,
                }
            })
            .collect();
        let base = create_manifest(entries).unwrap();
        Fixture {
            _dir: dir,
            store,
            base,
        }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
            .collect()
    }

    fn delta(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(path, text)| ((*path).to_string(), text.map(str::to_string)))
            .collect()
    }

    fn manifest_from(store: &BlobStore, files: &[(&str, &[u8])]) -> Manifest {
        let entries = files
            .iter()
            .map(|(path, bytes)| {
                let stored = store.put(bytes).unwrap();
                ManifestFile {
                    path: (*path).to_string(),
                    sha256: stored.sha256,
                    bytes: stored.bytes,
                }
            })
            .collect();
        create_manifest(entries).unwrap()
    }

    #[test]
    fn read_editable_sources_round_trips_only_editable_sources() {
        let fx = fixture();
        let sources = read_editable_sources(&fx.base, &fx.store).unwrap();
        assert_eq!(
            sources,
            map(&[("index.html", HTML), ("style.css", STYLE)])
        );
    }

    #[test]
    fn read_editable_sources_skips_non_editable_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let html = store.put(ROOT.as_bytes()).unwrap();
        let manifest = create_manifest(vec![
            ManifestFile {
                path: "index.html".into(),
                sha256: html.sha256,
                bytes: html.bytes,
            },
            // Non-editable entry whose blob does not exist: it must not be read.
            ManifestFile {
                path: "assets/art.svg".into(),
                sha256: sha256_hex(b"missing-blob"),
                bytes: 12,
            },
        ])
        .unwrap();
        let sources = read_editable_sources(&manifest, &store).unwrap();
        assert_eq!(sources, map(&[("index.html", ROOT)]));
    }

    #[test]
    fn read_editable_sources_strips_one_leading_utf8_bom_after_verifying_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(HTML.as_bytes());
        // Manifest records the original (pre-strip) byte count and hash.
        let manifest = manifest_from(&store, &[("index.html", &with_bom)]);
        let sources = read_editable_sources(&manifest, &store).unwrap();
        assert_eq!(sources, map(&[("index.html", HTML)]));

        // Only one leading BOM is stripped; a second U+FEFF remains.
        let mut double_bom = vec![0xEF, 0xBB, 0xBF];
        double_bom.extend_from_slice(&with_bom);
        let manifest = manifest_from(&store, &[("index.html", &double_bom)]);
        let sources = read_editable_sources(&manifest, &store).unwrap();
        assert_eq!(sources["index.html"], format!("\u{FEFF}{HTML}"));
    }

    #[test]
    fn read_editable_sources_rejects_invalid_utf8_and_invalid_source_text() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        for bytes in [
            vec![0xFF, 0xFE, b'a'],
            vec![b'a', 0xC3],     // truncated two-byte sequence
            vec![0xED, 0xA0, 0x80], // UTF-8 encoded surrogate half
        ] {
            let manifest = manifest_from(&store, &[("index.html", &bytes)]);
            let err = read_editable_sources(&manifest, &store).unwrap_err();
            assert_eq!(err.code, "INVALID_SOURCE", "bytes: {bytes:?}");
        }
        // Valid UTF-8 but invalid source text (NUL).
        let manifest = manifest_from(&store, &[("index.html", b"a\0b")]);
        let err = read_editable_sources(&manifest, &store).unwrap_err();
        assert_eq!(err.code, "INVALID_SOURCE");
    }

    #[test]
    fn read_editable_sources_rejects_hash_and_size_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let original = b"<h1>hello</h1>";
        let stored = store.put(original).unwrap();
        let manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: stored.sha256.clone(),
            bytes: stored.bytes,
        }])
        .unwrap();

        // Declared size differs from the stored blob.
        let wrong_size = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: stored.sha256.clone(),
            bytes: stored.bytes - 1,
        }])
        .unwrap();
        let err = read_editable_sources(&wrong_size, &store).unwrap_err();
        assert_eq!(err.code, "BLOB_INTEGRITY");
        assert_eq!(err.message, "Invalid saved source bytes");

        // Same declared length, different content: sha256 mismatch.
        let blob = store.root.join(&stored.sha256[..2]).join(&stored.sha256);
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
        let tampered = b"<h1>hallo</h1>";
        assert_eq!(tampered.len(), original.len());
        fs::write(&blob, tampered).unwrap();
        let err = read_editable_sources(&manifest, &store).unwrap_err();
        assert_eq!(err.code, "BLOB_INTEGRITY");
        assert_eq!(err.message, "Invalid saved source bytes");
        // restore read-only mode so tempdir cleanup works on Windows/unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&blob, fs::Permissions::from_mode(0o440)).unwrap();
        }
    }

    #[test]
    fn read_editable_sources_rejects_invalid_manifest_hash_and_files() {
        let fx = fixture();
        let mut tampered = fx.base.clone();
        tampered.hash = "0".repeat(64);
        let err = read_editable_sources(&tampered, &fx.store).unwrap_err();
        assert_eq!(err.code, "INVALID_MANIFEST");
        assert_eq!(err.message, "Invalid saved manifest");

        // Files that fail manifest validation are rejected before reading blobs.
        let bad_files = Manifest {
            hash: fx.base.hash.clone(),
            files: vec![ManifestFile {
                path: "../escape.js".into(),
                sha256: sha256_hex(b"x"),
                bytes: 1,
            }],
        };
        assert!(read_editable_sources(&bad_files, &fx.store).is_err());
    }

    #[test]
    fn read_editable_sources_enforces_saved_editable_size_limit_without_reading_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        // Two editable entries summing to MAX_SOURCE_BYTES + 1; blobs are absent, so
        // the budget must be rejected before any read.
        let half = MAX_SOURCE_BYTES / 2 + 1;
        let digest = sha256_hex(b"absent");
        let manifest = create_manifest(vec![
            ManifestFile {
                path: "a.js".into(),
                sha256: digest.clone(),
                bytes: half,
            },
            ManifestFile {
                path: "b.js".into(),
                sha256: digest,
                bytes: half,
            },
        ])
        .unwrap();
        let err = read_editable_sources(&manifest, &store).unwrap_err();
        assert_eq!(err.code, "BUNDLE_TOO_LARGE");
        assert_eq!(err.message, "Saved sources exceed size limit");

        // Large non-editable entries do not count toward the editable budget.
        let html = store.put(ROOT.as_bytes()).unwrap();
        let ok = create_manifest(vec![
            ManifestFile {
                path: "index.html".into(),
                sha256: html.sha256,
                bytes: html.bytes,
            },
            ManifestFile {
                path: "assets/big.svg".into(),
                sha256: sha256_hex(b"big"),
                bytes: MAX_SOURCE_BYTES + 100,
            },
        ])
        .unwrap();
        assert_eq!(
            read_editable_sources(&ok, &store).unwrap(),
            map(&[("index.html", ROOT)])
        );
    }

    #[test]
    fn build_ai_candidate_applies_delta_and_keeps_non_editable_base_entries() {
        let fx = fixture();
        let sources = read_editable_sources(&fx.base, &fx.store).unwrap();
        let result = build_ai_candidate(
            &fx.base,
            &sources,
            &delta(&[("style.css", Some("body { color: blue }"))]),
        )
        .unwrap();
        assert_ne!(result.manifest.hash, fx.base.hash);
        for path in ["gsap.min.js", "assets/art.svg"] {
            let entry = result.manifest.files.iter().find(|f| f.path == path).unwrap();
            let base_entry = fx.base.files.iter().find(|f| f.path == path).unwrap();
            assert_eq!(entry, base_entry);
        }
        let style = result.manifest.files.iter().find(|f| f.path == "style.css").unwrap();
        assert_eq!(style.bytes, 20);
        assert_eq!(style.sha256, sha256_hex(b"body { color: blue }"));
        assert_eq!(
            result.changes,
            vec![SourceChange {
                path: "style.css".into(),
                before: Some(STYLE.to_string()),
                after: Some("body { color: blue }".to_string()),
            }]
        );
        // The manifest is canonical.
        let expected = create_manifest(result.manifest.files.clone()).unwrap();
        assert_eq!(expected, result.manifest);

        // Unchanged values are skipped entirely.
        let same = build_ai_candidate(&fx.base, &sources, &delta(&[("style.css", Some(STYLE))])).unwrap();
        assert_eq!(same.changes, vec![]);
        assert_eq!(same.manifest, fx.base);
    }

    #[test]
    fn build_ai_candidate_sorts_delta_keys_and_captures_before_after() {
        let fx = fixture();
        let sources = read_editable_sources(&fx.base, &fx.store).unwrap();
        // Insert in reverse order; BTreeMap iteration must still be sorted.
        let mut changes = BTreeMap::new();
        changes.insert("z.js".to_string(), Some("new-z".to_string()));
        changes.insert("style.css".to_string(), Some("body { color: blue }".to_string()));
        changes.insert("a.js".to_string(), Some("new-a".to_string()));
        let result = build_ai_candidate(&fx.base, &sources, &changes).unwrap();
        let paths: Vec<&str> = result.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, vec!["a.js", "style.css", "z.js"]);
        assert_eq!(
            result.changes[0],
            SourceChange {
                path: "a.js".into(),
                before: None,
                after: Some("new-a".into()),
            }
        );
        assert_eq!(
            result.changes[1],
            SourceChange {
                path: "style.css".into(),
                before: Some(STYLE.into()),
                after: Some("body { color: blue }".into()),
            }
        );
        // New files are added with UTF-8 byte length and matching hash.
        let z = result.manifest.files.iter().find(|f| f.path == "z.js").unwrap();
        assert_eq!(z.bytes, 5);
        assert_eq!(z.sha256, sha256_hex(b"new-z"));
    }

    #[test]
    fn build_ai_candidate_null_deletes_and_absent_delete_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let base = manifest_from(
            &store,
            &[
                ("index.html", ROOT.as_bytes()),
                ("extra.js", b"// extra"),
                ("gsap.min.js", b"fixed"),
            ],
        );
        let sources = read_editable_sources(&base, &store).unwrap();
        assert_eq!(
            sources,
            map(&[("index.html", ROOT), ("extra.js", "// extra")])
        );
        let result = build_ai_candidate(&base, &sources, &delta(&[("extra.js", None)])).unwrap();
        assert!(result.manifest.files.iter().all(|f| f.path != "extra.js"));
        assert!(result.manifest.files.iter().any(|f| f.path == "gsap.min.js"));
        assert_eq!(
            result.changes,
            vec![SourceChange {
                path: "extra.js".into(),
                before: Some("// extra".into()),
                after: None,
            }]
        );
        // Deleting a valid editable path that is not present is skipped.
        let skipped = build_ai_candidate(&base, &sources, &delta(&[("absent.js", None)])).unwrap();
        assert_eq!(skipped.changes, vec![]);
        assert_eq!(skipped.manifest, base);
        // Deleting index.html is allowed by the delta loop but rejected by the builder.
        let err = build_ai_candidate(&base, &sources, &delta(&[("index.html", None)])).unwrap_err();
        assert!(matches!(err, ContractError::Invalid(_)));
        // Adding a nested HTML scene must still satisfy composition inspection against
        // the combined candidate paths.
        let bad_scene = delta(&[(
            "parts/intro.html",
            Some(r#"<div data-composition-id="p" data-width="640" data-height="360" data-duration="2"><img src="missing.svg"></div>"#),
        )]);
        let err = build_ai_candidate(&base, &sources, &bad_scene).unwrap_err();
        assert_eq!(err, ContractError::Invalid("Missing local dependency".to_string()));
        let good_scene = delta(&[(
            "parts/intro.html",
            Some(r#"<div data-composition-id="p" data-width="640" data-height="360" data-duration="2"><script src="../gsap.min.js"></script></div>"#),
        )]);
        let built = build_ai_candidate(&base, &sources, &good_scene).unwrap();
        assert!(built.manifest.files.iter().any(|f| f.path == "parts/intro.html"));
    }

    #[test]
    fn build_ai_candidate_rejects_the_typescript_rejection_cases() {
        let fx = fixture();
        let sources = read_editable_sources(&fx.base, &fx.store).unwrap();
        let external = HTML.replace("assets/art.svg", "https://example.invalid/art.svg");
        let oversized = HTML.replace("1280", "9998");
        let large = "a".repeat(512_001);
        let cases: Vec<BTreeMap<String, Option<String>>> = vec![
            delta(&[("index.html", None)]),
            delta(&[("gsap.min.js", Some("edit"))]),
            delta(&[("__PONTA_RUNTIME.js", Some("edit"))]),
            delta(&[("assets/art.svg", None)]),
            delta(&[("assets/../extra.js", Some("edit"))]),
            delta(&[("STYLE.css", Some("edit"))]),
            delta(&[("style.css", None)]),
            delta(&[("index.html", Some(&external))]),
            delta(&[("index.html", Some(&oversized))]),
            delta(&[("large.js", Some(&large))]),
            delta(&[("bad.js", Some("a\0b"))]),
        ];
        for case in cases {
            let err = build_ai_candidate(&fx.base, &sources, &case).unwrap_err();
            assert!(matches!(err, ContractError::Invalid(_)), "delta keys {:?}: {err:?}", case.keys().collect::<Vec<_>>());
        }

        // Nine 100_000-char CJK files: each fits sourceText (100_000 UTF-16 units)
        // but together exceed the 2 MiB UTF-8 editable budget.
        let mut big = BTreeMap::new();
        for index in 0..9 {
            big.insert(format!("{index}.js"), Some("界".repeat(100_000)));
        }
        assert_eq!(
            build_ai_candidate(&fx.base, &sources, &big).unwrap_err(),
            ContractError::BundleTooLarge
        );
    }

    #[test]
    fn build_ai_candidate_drops_editable_base_files_absent_from_sources() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let base = manifest_from(
            &store,
            &[
                ("index.html", ROOT.as_bytes()),
                ("old.js", b"// old"),
                ("gsap.min.js", b"fixed"),
            ],
        );
        // `sources` omits old.js: editable base files are rebuilt from `sources` only.
        let sources = map(&[("index.html", ROOT)]);
        let result = build_ai_candidate(&base, &sources, &BTreeMap::new()).unwrap();
        assert!(result.manifest.files.iter().all(|f| f.path != "old.js"));
        assert!(result.manifest.files.iter().any(|f| f.path == "gsap.min.js"));
        assert_eq!(result.changes, vec![]);
    }

    #[test]
    fn source_change_serializes_nulls_and_round_trips() {
        let change = SourceChange {
            path: "style.css".into(),
            before: Some(STYLE.into()),
            after: None,
        };
        let value = serde_json::to_value(&change).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "path": "style.css",
                "before": STYLE,
                "after": null,
            })
        );
        let back: SourceChange = serde_json::from_value(value).unwrap();
        assert_eq!(back, change);
    }

    #[test]
    fn read_editable_sources_surfaces_store_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().join("blobs")).unwrap();
        let manifest = create_manifest(vec![ManifestFile {
            path: "index.html".into(),
            sha256: sha256_hex(b"never stored"),
            bytes: 12,
        }])
        .unwrap();
        let err = read_editable_sources(&manifest, &store).unwrap_err();
        assert_eq!(err.code, "BLOB_NOT_FOUND");
        assert_eq!(err.message, "Blob not found");
    }
}
