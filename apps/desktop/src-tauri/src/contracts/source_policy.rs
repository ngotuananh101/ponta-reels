use super::composition::{inspect_composition, Limits};
use super::error::ContractError;
use super::manifest::{create_manifest, sha256_hex, validate_path, Manifest, ManifestFile};
use std::collections::{BTreeMap, HashSet};

/// Maximum combined bytes of editable sources in a manifest (2 MiB), matching
/// `maxSourceBytes` in `packages/contracts/source-policy.ts`.
pub const MAX_SOURCE_BYTES: u64 = 2_097_152;
/// Maximum combined bytes of a whole bundle (256 MiB), matching
/// `maxBundleBytes` in `packages/contracts/source-policy.ts`.
pub const MAX_BUNDLE_BYTES: u64 = 268_435_456;
/// Maximum length of one source text in UTF-16 code units, matching
/// `sourceText` (`z.string().max(512_000)`) in `packages/contracts/source-policy.ts`.
pub const MAX_SOURCE_TEXT: usize = 512_000;

/// Maximum number of files (editable plus fixed) in a source manifest,
/// matching the `entries.length + fixed.length > 128` check in
/// `packages/contracts/source-policy.ts`.
const MAX_BUNDLE_FILES: usize = 128;
/// Non-editable runtime segments excluded by `editableSourcePath`.
const RUNTIME_SEGMENTS: [&str; 2] = ["gsap.min.js", "__ponta_runtime.js"];

fn invalid(message: &str) -> ContractError {
    ContractError::invalid(message)
}

/// Node `path.extname` on a validated logical path (ASCII `/`-separated
/// segments). Valid segments never start or end with `.`, so the extension is
/// the suffix from the last `.` in the final segment.
fn extension(path: &str) -> &str {
    let basename = path.rsplit('/').next().unwrap_or(path);
    match basename.rfind('.') {
        Some(index) => &basename[index..],
        None => "",
    }
}

/// Mirrors `isEditableSource` / `editableSourcePath` in
/// `packages/contracts/source-policy.ts`: a valid manifest path ending in
/// `.html`, `.css` or `.js` (case-sensitive, like `path.extname`) with no
/// `gsap.min.js` or `__ponta_runtime.js` segment (case-insensitive).
pub fn is_editable_source(path: &str) -> bool {
    if validate_path(path).is_err() {
        return false;
    }
    if !matches!(extension(path), ".html" | ".css" | ".js") {
        return false;
    }
    !path.split('/').any(|part| {
        let lower = part.to_ascii_lowercase();
        RUNTIME_SEGMENTS.contains(&lower.as_str())
    })
}

/// Mirrors `sourceText` in `packages/contracts/source-policy.ts`:
/// `z.string().max(512_000)` counts UTF-16 code units (JS string length),
/// and NUL characters are rejected.
pub fn validate_source_text(text: &str) -> Result<(), ContractError> {
    if text.contains('\0') || text.encode_utf16().count() > MAX_SOURCE_TEXT {
        return Err(invalid("Invalid source text"));
    }
    Ok(())
}

/// Mirrors `buildSourceManifest` in `packages/contracts/source-policy.ts`:
/// requires a non-blank `index.html`, at most 128 entries including `fixed`,
/// valid editable source paths and texts, editable UTF-8 byte budget
/// (`MAX_SOURCE_BYTES`), canonical manifest creation (`create_manifest`),
/// total bundle byte budget (`MAX_BUNDLE_BYTES`) and composition inspection
/// of every `.html` editable source against the combined manifest paths.
pub fn build_source_manifest(
    files: &BTreeMap<String, String>,
    fixed: Vec<ManifestFile>,
) -> Result<Manifest, ContractError> {
    if files.get("index.html").is_none_or(|text| text.trim().is_empty()) {
        return Err(invalid("Invalid composition bundle"));
    }
    if files.len().saturating_add(fixed.len()) > MAX_BUNDLE_FILES {
        return Err(invalid("Invalid composition bundle"));
    }
    let mut sources: Vec<ManifestFile> = Vec::with_capacity(files.len());
    let mut editable_bytes: u64 = 0;
    for (path, text) in files {
        if !is_editable_source(path) {
            return Err(invalid("Invalid editable source path"));
        }
        validate_source_text(text)?;
        let size = text.len() as u64;
        editable_bytes = editable_bytes.saturating_add(size);
        if editable_bytes > MAX_SOURCE_BYTES {
            return Err(ContractError::BundleTooLarge);
        }
        sources.push(ManifestFile {
            path: path.clone(),
            sha256: sha256_hex(text.as_bytes()),
            bytes: size,
        });
    }
    let mut combined = fixed;
    combined.extend(sources);
    let manifest = create_manifest(combined)?;
    let bundle_bytes = manifest
        .files
        .iter()
        .fold(0u64, |total, file| total.saturating_add(file.bytes));
    if bundle_bytes > MAX_BUNDLE_BYTES {
        return Err(ContractError::BundleTooLarge);
    }
    let paths: HashSet<String> = manifest.files.iter().map(|file| file.path.clone()).collect();
    for (path, text) in files {
        if path.ends_with(".html") {
            inspect_composition(text, path, &paths, Limits::default())?;
        }
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r#"<div data-composition-id="sample" data-width="1280" data-height="720" data-duration="5"></div>"#;
    const HTML: &str = r#"<main data-composition-id="sample" data-width="1280" data-height="720" data-duration="5"><img src="assets/art.svg"><script src="gsap.min.js"></script><link href="style.css" rel="stylesheet"></main>"#;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
            .collect()
    }

    fn fixed(path: &str, data: &[u8]) -> ManifestFile {
        ManifestFile {
            path: path.to_string(),
            sha256: sha256_hex(data),
            bytes: data.len() as u64,
        }
    }

    #[test]
    fn constants_match_typescript() {
        assert_eq!(MAX_SOURCE_BYTES, 2_097_152);
        assert_eq!(MAX_BUNDLE_BYTES, 268_435_456);
        assert_eq!(MAX_SOURCE_TEXT, 512_000);
    }

    #[test]
    fn is_editable_source_allows_only_html_css_js_excluding_runtime_files() {
        for path in ["index.html", "styles.css", "animation.js", "parts/intro.html", "a/b/c.js", "a/b/c.css"] {
            assert!(is_editable_source(path), "expected editable: {path}");
        }
        for path in [
            "assets/art.svg",
            "gsap.min.js",
            "desktop/GSAP.MIN.JS",
            "__ponta_runtime.js",
            "a/__ponta_runtime.js",
            "desktop/__PONTA_RUNTIME.JS",
            "index.txt",
            "index.htm",
            ".html",
            "html",
            "../index.html",
            "/index.html",
            "a\\b.html",
            "a//b.js",
            "index.html/",
        ] {
            assert!(!is_editable_source(path), "expected non-editable: {path}");
        }
    }

    #[test]
    fn validate_source_text_counts_utf16_units_and_rejects_nul() {
        assert_eq!(validate_source_text(&"a".repeat(MAX_SOURCE_TEXT)), Ok(()));
        assert_eq!(validate_source_text(&"a".repeat(MAX_SOURCE_TEXT + 1)), Err(ContractError::Invalid("Invalid source text".to_string())));
        // 512_000 UTF-16 units made of 2-unit supplementary chars (256_000 * 2 = 512_000).
        let astral = "\u{1F600}".repeat(256_000);
        assert_eq!(astral.encode_utf16().count(), MAX_SOURCE_TEXT);
        assert_eq!(validate_source_text(&astral), Ok(()));
        let over_astral = format!("{astral}a");
        assert_eq!(over_astral.encode_utf16().count(), MAX_SOURCE_TEXT + 1);
        assert_eq!(validate_source_text(&over_astral), Err(ContractError::Invalid("Invalid source text".to_string())));
        // BMP multibyte chars count as one UTF-16 unit each, not 3 UTF-8 bytes.
        let bmp = "界".repeat(MAX_SOURCE_TEXT);
        assert_eq!(bmp.len(), 3 * MAX_SOURCE_TEXT);
        assert_eq!(validate_source_text(&bmp), Ok(()));
        assert_eq!(validate_source_text(&format!("{bmp}界")), Err(ContractError::Invalid("Invalid source text".to_string())));
        for text in ["\0", "a\0b", &format!("{}\0", "a".repeat(10))] {
            assert_eq!(validate_source_text(text), Err(ContractError::Invalid("Invalid source text".to_string())));
        }
        assert_eq!(validate_source_text(""), Ok(()));
    }

    #[test]
    fn build_source_manifest_requires_non_blank_index_html() {
        let files = map(&[("style.css", "body {}")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", ""), ("style.css", "body {}")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", " \n\t\r "), ("style.css", "body {}")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
    }

    #[test]
    fn build_source_manifest_builds_canonical_manifest_from_sources_and_fixed() {
        let files = map(&[("index.html", HTML), ("style.css", "body { color: red }")]);
        let manifest = build_source_manifest(
            &files,
            vec![fixed("gsap.min.js", b"fixed"), fixed("assets/art.svg", b"<svg/>")],
        )
        .unwrap();
        let expected = create_manifest(vec![
            ManifestFile {
                path: "index.html".into(),
                sha256: sha256_hex(HTML.as_bytes()),
                bytes: HTML.len() as u64,
            },
            ManifestFile {
                path: "style.css".into(),
                sha256: sha256_hex(b"body { color: red }"),
                bytes: 19,
            },
            fixed("gsap.min.js", b"fixed"),
            fixed("assets/art.svg", b"<svg/>"),
        ])
        .unwrap();
        assert_eq!(manifest, expected);
        // bytes are UTF-8 byte length, not UTF-16 units.
        let files = map(&[("index.html", ROOT), ("a.js", "界")]);
        let manifest = build_source_manifest(&files, vec![]).unwrap();
        let entry = manifest.files.iter().find(|file| file.path == "a.js").unwrap();
        assert_eq!(entry.bytes, 3);
        assert_eq!(entry.sha256, sha256_hex("界".as_bytes()));
    }

    #[test]
    fn build_source_manifest_enforces_editable_source_budget_in_utf8_bytes() {
        // Editable files totaling exactly 2 MiB are accepted; each file is
        // within the per-file 512_000 UTF-16 unit limit.
        let full = "a".repeat(MAX_SOURCE_TEXT);
        let root_len = ROOT.len() as u64;
        let tail_len = (MAX_SOURCE_BYTES - root_len - 4 * MAX_SOURCE_TEXT as u64) as usize;
        assert!(tail_len > 0 && tail_len <= MAX_SOURCE_TEXT);
        let tail = "a".repeat(tail_len);
        let mut ok = map(&[("index.html", ROOT)]);
        for name in ["a.js", "b.js", "c.js", "d.js"] {
            ok.insert(name.to_string(), full.clone());
        }
        ok.insert("e.js".to_string(), tail.clone());
        let total: u64 = ok.values().map(|text| text.len() as u64).sum();
        assert_eq!(total, MAX_SOURCE_BYTES);
        assert!(build_source_manifest(&ok, vec![]).is_ok());
        // One extra byte over 2 MiB is rejected with BundleTooLarge.
        let mut over = ok.clone();
        over.insert("e.js".to_string(), format!("{tail}a"));
        assert_eq!(build_source_manifest(&over, vec![]), Err(ContractError::BundleTooLarge));
        // Per-file UTF-16 limits can be satisfied while the UTF-8 byte sum overflows:
        // three files of 400_000 'é' = 800_000 UTF-8 bytes each -> 2_400_000 total.
        let chunk = "é".repeat(400_000);
        let files = map(&[("index.html", ROOT), ("a.js", &chunk), ("b.js", &chunk), ("c.js", &chunk)]);
        assert_eq!(build_source_manifest(&files, vec![]), Err(ContractError::BundleTooLarge));
    }

    #[test]
    fn build_source_manifest_counts_index_html_in_editable_budget() {
        // index.html is editable, so its bytes count toward the 2 MiB budget:
        // fill the budget around ROOT and check the exact boundary.
        let root_len = ROOT.len() as u64;
        let remaining = MAX_SOURCE_BYTES - root_len;
        let full = "a".repeat(MAX_SOURCE_TEXT);
        let full_files = (remaining / MAX_SOURCE_TEXT as u64) as usize;
        let tail = "a".repeat((remaining - full_files as u64 * MAX_SOURCE_TEXT as u64) as usize);
        let mut ok = map(&[("index.html", ROOT)]);
        for index in 0..full_files {
            ok.insert(format!("{index}.js"), full.clone());
        }
        ok.insert("tail.js".to_string(), tail.clone());
        let total: u64 = ok.values().map(|text| text.len() as u64).sum();
        assert_eq!(total, MAX_SOURCE_BYTES);
        assert!(build_source_manifest(&ok, vec![]).is_ok());
        ok.insert("tail.js".to_string(), format!("{tail}a"));
        assert_eq!(build_source_manifest(&ok, vec![]), Err(ContractError::BundleTooLarge));
    }

    #[test]
    fn build_source_manifest_enforces_total_bundle_budget() {
        // Fixed entries alone can exceed 256 MiB (each <= MAX_BLOB_BYTES).
        let big = |index: usize, bytes: u64| {
            let digest = sha256_hex(format!("big-{index}").as_bytes());
            ManifestFile {
                path: format!("big{index}.bin"),
                sha256: digest,
                bytes,
            }
        };
        let files = map(&[("index.html", ROOT)]);
        // 256 MiB exactly: 268_435_456 = 256 * 1_048_576, split to stay under MAX_BLOB_BYTES.
        let exact = vec![big(0, 200_000_000), big(1, MAX_BUNDLE_BYTES - 200_000_000 - ROOT.len() as u64)];
        assert!(build_source_manifest(&files, exact).is_ok());
        let over = vec![big(0, 200_000_000), big(1, MAX_BUNDLE_BYTES - 200_000_000 - ROOT.len() as u64 + 1)];
        assert_eq!(build_source_manifest(&files, over), Err(ContractError::BundleTooLarge));
    }

    #[test]
    fn build_source_manifest_rejects_more_than_128_entries_including_fixed() {
        let mut files = BTreeMap::new();
        files.insert("index.html".to_string(), ROOT.to_string());
        for index in 1..128 {
            files.insert(format!("f{index}.js"), "x".to_string());
        }
        assert_eq!(files.len(), 128);
        assert!(build_source_manifest(&files, vec![]).is_ok());
        files.insert("f128.js".to_string(), "x".to_string());
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        // 127 editable + 1 fixed = 128 ok; one more fixed entry rejected.
        let mut small = map(&[("index.html", ROOT)]);
        for index in 1..127 {
            small.insert(format!("f{index}.js"), "x".to_string());
        }
        assert_eq!(small.len(), 127);
        assert!(build_source_manifest(&small, vec![fixed("a.bin", b"a")]).is_ok());
        assert!(matches!(
            build_source_manifest(&small, vec![fixed("a.bin", b"a"), fixed("b.bin", b"b")]),
            Err(ContractError::Invalid(_))
        ));
    }

    #[test]
    fn build_source_manifest_rejects_invalid_paths_and_text_and_non_editable_paths() {
        let files = map(&[("index.html", ROOT), ("assets/art.svg", "<svg/>")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", ROOT), ("gsap.min.js", "fixed")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", ROOT), ("__ponta_runtime.js", "runtime")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", ROOT), ("../evil.js", "x")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", ROOT), ("large.js", &"a".repeat(MAX_SOURCE_TEXT + 1))]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", ROOT), ("bad.js", "a\0b")]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        let files = map(&[("index.html", &format!("{ROOT}\0"))]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
    }

    #[test]
    fn build_source_manifest_inspects_every_html_against_combined_paths() {
        // Missing dependency on index.html.
        let files = map(&[("index.html", r#"<div data-composition-id="s" data-width="1280" data-height="720" data-duration="5"><img src="assets/art.svg"></div>"#)]);
        assert_eq!(
            build_source_manifest(&files, vec![]),
            Err(ContractError::Invalid("Missing local dependency".to_string()))
        );
        // Dependency provided by a fixed entry is found.
        assert!(build_source_manifest(&files, vec![fixed("assets/art.svg", b"<svg/>")]).is_ok());
        // External dependency rejected.
        let files = map(&[("index.html", r#"<div data-composition-id="s" data-width="1280" data-height="720" data-duration="5"><img src="https://example.invalid/a.svg"></div>"#)]);
        assert_eq!(
            build_source_manifest(&files, vec![]),
            Err(ContractError::Invalid("Only local bundle dependencies are supported".to_string()))
        );
        // Oversized dimensions rejected.
        let files = map(&[("index.html", r#"<div data-composition-id="s" data-width="9998" data-height="720" data-duration="5"></div>"#)]);
        assert!(matches!(build_source_manifest(&files, vec![]), Err(ContractError::Invalid(_))));
        // Every .html file is inspected, not just index.html: a nested HTML scene with a
        // missing dependency is rejected even when index.html is valid.
        let nested = map(&[
            ("index.html", ROOT),
            ("parts/intro.html", r#"<div data-composition-id="p" data-width="640" data-height="360" data-duration="2"><img src="missing.svg"></div>"#),
        ]);
        assert_eq!(
            build_source_manifest(&nested, vec![]),
            Err(ContractError::Invalid("Missing local dependency".to_string()))
        );
        // The nested scene resolves relative paths against its own directory and sees
        // paths from other editable sources and fixed entries combined.
        let nested = map(&[
            ("index.html", ROOT),
            ("parts/intro.html", r#"<div data-composition-id="p" data-width="640" data-height="360" data-duration="2"><img src="../assets/mark.svg"><script src="../anim.js"></script></div>"#),
            ("anim.js", "// anim"),
        ]);
        assert!(build_source_manifest(&nested, vec![fixed("assets/mark.svg", b"<svg/>")]).is_ok());
        // A non-HTML file is not inspected.
        let not_html = map(&[("index.html", ROOT), ("a.js", "<img src=\"missing.svg\">")]);
        assert!(build_source_manifest(&not_html, vec![]).is_ok());
    }
}
