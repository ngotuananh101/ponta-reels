use super::error::ContractError;
use super::manifest::validate_path;
use scraper::{ElementRef, Html};
use std::collections::HashSet;

const DEFAULT_MAX_PIXELS: u64 = 2_073_600;
const DEFAULT_MAX_DURATION_SECONDS: f64 = 120.0;
const MAX_DIMENSION: u32 = 1920;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub max_pixels: u64,
    pub max_duration_seconds: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: DEFAULT_MAX_PIXELS,
            max_duration_seconds: DEFAULT_MAX_DURATION_SECONDS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Composition {
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
}

fn invalid(message: &str) -> ContractError {
    ContractError::invalid(message)
}

/// Matches `^data:(image|audio|video)/` case-insensitively.
fn is_inline_media(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    ["data:image/", "data:audio/", "data:video/"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// Matches `^[a-z][a-z0-9+.-]*:` case-insensitively.
fn has_scheme(href: &str) -> bool {
    let bytes = href.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let mut index = 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b':' {
            return true;
        }
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')) {
            return false;
        }
        index += 1;
    }
    false
}

fn dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) if index > 0 => &path[..index],
        Some(_) => "/",
        None => ".",
    }
}

/// Normalizes `href` relative to `dir` with POSIX semantics equivalent to
/// `posix.normalize(posix.join(dir, href))`, without filesystem access.
/// Returns `None` when the result is absolute, is `.` (cannot be a logical
/// path), or escapes the bundle root.
pub fn normalize_relative(dir: &str, href: &str) -> Option<String> {
    if href.starts_with('/') || dir.starts_with('/') {
        return None;
    }
    let joined = if dir.is_empty() || dir == "." {
        href.to_string()
    } else {
        format!("{dir}/{href}")
    };
    let trailing_slash = joined.ends_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return None;
    }
    let mut normalized = segments.join("/");
    if trailing_slash {
        normalized.push('/');
    }
    Some(normalized)
}

/// JS-like number parsing: `trim()`, then accept only decimal numeric
/// literals as `Number(raw)` does (`f64::from_str` alone would accept
/// `inf`/`infinity`), reject empty and non-finite values.
fn parse_finite(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let int_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let int_digits = index - int_start;
    let mut frac_digits = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let frac_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        frac_digits = index - frac_start;
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let exp_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == exp_start {
            return None;
        }
    }
    if index != bytes.len() {
        return None;
    }
    let value = trimmed.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

struct RootAttributes {
    width: Option<f64>,
    height: Option<f64>,
    seconds: Option<f64>,
}

struct Inspector<'a> {
    paths: &'a HashSet<String>,
    path: &'a str,
    limits: Limits,
    ids: HashSet<String>,
    hf_ids: HashSet<String>,
    root: Option<RootAttributes>,
}

impl<'a> Inspector<'a> {
    fn inspect_element(&mut self, element: ElementRef<'_>) -> Result<(), ContractError> {
        let value = element.value();
        if value.name() == "base" {
            return Err(invalid("Composition must use relative bundle paths"));
        }
        for (attribute, seen) in [("id", &mut self.ids), ("data-hf-id", &mut self.hf_ids)] {
            if let Some(id) = value.attr(attribute) {
                if !id.is_empty() && !seen.insert(id.to_string()) {
                    return Err(invalid("Duplicate element identifier"));
                }
            }
        }
        let mut references = vec![
            value.attr("src"),
            value.attr("poster"),
            value.attr("data-composition-src"),
        ];
        if value.name() == "link" {
            references.push(value.attr("href"));
        }
        for href in references.into_iter().flatten() {
            self.check_reference(href)?;
        }
        for attribute in ["data-start", "data-duration", "data-end"] {
            if let Some(raw) = value.attr(attribute) {
                if !parse_finite(raw).is_some_and(|value| value >= 0.0) {
                    return Err(invalid("Composition timing must be finite"));
                }
            }
        }
        if let (Some(width), Some(height)) = (value.attr("data-width"), value.attr("data-height")) {
            if self.root.is_none()
                && value
                    .attr("data-composition-id")
                    .is_some_and(|id| !id.is_empty())
            {
                self.root = Some(RootAttributes {
                    width: parse_finite(width),
                    height: parse_finite(height),
                    seconds: value.attr("data-duration").and_then(parse_finite),
                });
            }
        }
        Ok(())
    }

    fn check_reference(&self, href: &str) -> Result<(), ContractError> {
        if is_inline_media(href) {
            return Ok(());
        }
        if href.is_empty()
            || href.starts_with('/')
            || has_scheme(href)
            || href
                .bytes()
                .any(|byte| matches!(byte, b'\\' | b'?' | b'#' | b'%'))
        {
            return Err(invalid("Only local bundle dependencies are supported"));
        }
        let resolved = normalize_relative(dirname(self.path), href)
            .ok_or_else(|| invalid("Only local bundle dependencies are supported"))?;
        if validate_path(&resolved).is_err() {
            return Err(invalid("Only local bundle dependencies are supported"));
        }
        if !self.paths.contains(&resolved) {
            return Err(invalid("Missing local dependency"));
        }
        Ok(())
    }

    fn finish(self) -> Result<Composition, ContractError> {
        let over_limit = || invalid("Composition exceeds dimensions or duration limits");
        let root = self.root.ok_or_else(over_limit)?;
        let width = root
            .width
            .and_then(whole_dimension)
            .ok_or_else(over_limit)?;
        let height = root
            .height
            .and_then(whole_dimension)
            .ok_or_else(over_limit)?;
        let seconds = root.seconds.ok_or_else(over_limit)?;
        if width < 2
            || height < 2
            || width > MAX_DIMENSION
            || height > MAX_DIMENSION
            || width % 2 != 0
            || height % 2 != 0
            || u64::from(width) * u64::from(height) > self.limits.max_pixels
            || !seconds.is_finite()
            || seconds <= 0.0
            || seconds > self.limits.max_duration_seconds
        {
            return Err(over_limit());
        }
        Ok(Composition {
            width,
            height,
            seconds,
        })
    }
}

/// Interprets a parsed `f64` as a non-negative dimension only when it is a
/// finite whole number representable as `u32` (`fract() == 0`).
fn whole_dimension(value: f64) -> Option<u32> {
    if value.fract() != 0.0 || value < 0.0 || value > f64::from(u32::MAX) {
        return None;
    }
    Some(value as u32)
}

/// Inspects a HyperFrames HTML composition and returns the dimensions and
/// duration declared by its first `data-composition-id` root in document
/// order (`data-width` and `data-height` present). Mirrors
/// `inspectComposition` in `packages/contracts/composition.ts`, except that
/// the first qualifying root is selected in document order rather than via a
/// reversed sibling stack. The whole tree is still validated.
pub fn inspect_composition(
    html: &str,
    path: &str,
    paths: &HashSet<String>,
    limits: Limits,
) -> Result<Composition, ContractError> {
    let document = Html::parse_document(html);
    let mut inspector = Inspector {
        paths,
        path,
        limits,
        ids: HashSet::new(),
        hf_ids: HashSet::new(),
        root: None,
    };
    for element in document.tree.nodes().filter_map(ElementRef::wrap) {
        inspector.inspect_element(element)?;
    }
    inspector.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const ROOT: &str = r#"<div data-composition-id="sample" data-width="1280" data-height="720" data-duration="5" data-start="0"></div>"#;

    fn paths(values: &[&str]) -> HashSet<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn inspect(html: &str, path: &str, files: &[&str]) -> Result<Composition, ContractError> {
        inspect_composition(html, path, &paths(files), Limits::default())
    }

    #[test]
    fn parse_finite_matches_js_number_rules() {
        assert_eq!(parse_finite(" 5 "), Some(5.0));
        assert_eq!(parse_finite(".5"), Some(0.5));
        assert_eq!(parse_finite("0x10"), None);
        assert_eq!(parse_finite("0"), Some(0.0));
        assert_eq!(parse_finite("-0"), Some(-0.0));
        assert_eq!(parse_finite("NaN"), None);
        assert_eq!(parse_finite("inf"), None);
        assert_eq!(parse_finite("infinity"), None);
        assert_eq!(parse_finite("-inf"), None);
        assert_eq!(parse_finite("1e999"), None);
        assert_eq!(parse_finite("1e2"), Some(100.0));
        assert_eq!(parse_finite("-0.5"), Some(-0.5));
        assert_eq!(parse_finite("+2"), Some(2.0));
        assert_eq!(parse_finite("1."), Some(1.0));
        assert_eq!(parse_finite("1e"), None);
        assert_eq!(parse_finite("1e+"), None);
        assert_eq!(parse_finite("."), None);
        assert_eq!(parse_finite("+"), None);
        assert_eq!(parse_finite("1_000"), None);
        assert_eq!(parse_finite("1,5"), None);
        assert_eq!(parse_finite(""), None);
        assert_eq!(parse_finite("   "), None);
        assert_eq!(parse_finite("5px"), None);
    }

    #[test]
    fn limits_default_matches_contract() {
        let limits = Limits::default();
        assert_eq!(limits.max_pixels, 2_073_600);
        assert_eq!(limits.max_duration_seconds, 120.0);
    }

    #[test]
    fn reads_native_root_and_demo_html() {
        let html = format!(r#"<i data-width="1"></i>{ROOT}"#);
        assert_eq!(
            inspect(&html, "index.html", &["index.html"]).unwrap(),
            Composition {
                width: 1280,
                height: 720,
                seconds: 5.0
            }
        );
        let demo = include_str!("../../../../../fixtures/demo/index.html");
        let files = [
            "index.html",
            "styles.css",
            "assets/mark.svg",
            "assets/tone.wav",
            "gsap.min.js",
            "animation.js",
        ];
        assert_eq!(
            inspect(demo, "index.html", &files).unwrap(),
            Composition {
                width: 1280,
                height: 720,
                seconds: 5.0
            }
        );
    }

    #[test]
    fn rejects_base_tag() {
        for html in [
            format!(r#"<base href="https://example.com/">{ROOT}"#),
            format!(r#"<base>{ROOT}"#),
        ] {
            assert_eq!(
                inspect(&html, "index.html", &["index.html"]),
                Err(ContractError::Invalid(
                    "Composition must use relative bundle paths".into()
                ))
            );
        }
    }

    #[test]
    fn rejects_duplicate_ids() {
        for html in [
            format!(r#"{ROOT}<b id="a"></b><i id="a"></i>"#),
            format!(r#"<b id="a"></b>{ROOT}<i id="a"></i>"#),
            format!(r#"<b data-hf-id="x"></b><i data-hf-id="x"></i>{ROOT}"#),
        ] {
            assert_eq!(
                inspect(&html, "index.html", &["index.html"]),
                Err(ContractError::Invalid(
                    "Duplicate element identifier".into()
                ))
            );
        }
    }

    #[test]
    fn allows_distinct_and_empty_identifiers() {
        let html = format!(
            r#"{ROOT}<b id="a" data-hf-id="a"></b><i id="b" data-hf-id="b"></i><u id=""></u><s id=""></s>"#
        );
        assert!(inspect(&html, "index.html", &["index.html"]).is_ok());
    }

    #[test]
    fn rejects_external_references_on_all_reference_attributes() {
        let bad = [
            "https://example.com/x.png",
            "HTTPS://EXAMPLE.COM/x.png",
            "//example.com/x.png",
            "/assets/x.png",
            r"assets\x.png",
            "assets/x.png?v=1",
            "assets/x.png#frag",
            "assets/x%20y.png",
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "mailto:a@b.c",
            "data:text/html,<script>alert(1)</script>",
            "data:application/javascript,alert(1)",
        ];
        for href in bad {
            for html in [
                format!(r#"{ROOT}<img src="{href}">"#),
                format!(r#"{ROOT}<video poster="{href}"></video>"#),
                format!(r#"{ROOT}<template data-composition-src="{href}"></template>"#),
                format!(r#"<link rel="stylesheet" href="{href}">{ROOT}"#),
            ] {
                assert_eq!(
                    inspect(&html, "index.html", &["index.html"]),
                    Err(ContractError::Invalid(
                        "Only local bundle dependencies are supported".into()
                    )),
                    "href: {href}, html: {html}"
                );
            }
        }
    }

    #[test]
    fn allows_data_media_and_checks_link_and_other_hrefs_only_on_their_attributes() {
        for uri in [
            "data:image/png;base64,AAAA",
            "DATA:IMAGE/PNG;base64,AAAA",
            "data:audio/wav;base64,AAAA",
            "data:video/mp4;base64,AAAA",
        ] {
            let html = format!(
                r#"{ROOT}<img src="{uri}"><video poster="{uri}"></video><template data-composition-src="{uri}"></template>"#
            );
            assert!(inspect(&html, "index.html", &[]).is_ok(), "uri: {uri}");
        }
        // `data-composition-src` is treated as a reference on any element (TS parity,
        // including `<script>`).
        let script = format!(r#"{ROOT}<script data-composition-src="./part.html"></script>"#);
        assert!(inspect(&script, "index.html", &["index.html", "part.html"]).is_ok());
        assert_eq!(
            inspect(&script, "index.html", &["index.html"]),
            Err(ContractError::Invalid("Missing local dependency".into()))
        );
        // `href` is a reference only on `<link>`; other `href` values are ignored.
        let html = format!(
            r#"<link rel="stylesheet" href="./styles.css"><a href="https://example.com">x</a>{ROOT}"#
        );
        assert!(inspect(&html, "index.html", &["index.html", "styles.css"]).is_ok());
        // `src` on any element, including link, is still a reference.
        let html = format!(r#"<link rel="stylesheet" src="https://example.com/x.css">{ROOT}"#);
        assert_eq!(
            inspect(&html, "index.html", &["index.html"]),
            Err(ContractError::Invalid(
                "Only local bundle dependencies are supported".into()
            ))
        );
    }

    #[test]
    fn resolves_relative_references_against_html_directory() {
        let html =
            format!(r#"{ROOT}<img src="./assets/mark.svg"><script src="../shared.js"></script>"#);
        assert!(inspect(
            &html,
            "scenes/a.html",
            &["scenes/assets/mark.svg", "shared.js"]
        )
        .is_ok());
        assert_eq!(
            inspect(&html, "scenes/a.html", &["assets/mark.svg", "shared.js"]),
            Err(ContractError::Invalid("Missing local dependency".into()))
        );
        assert_eq!(
            inspect(
                &html,
                "scenes/nested/a.html",
                &["scenes/assets/mark.svg", "shared.js"]
            ),
            Err(ContractError::Invalid("Missing local dependency".into()))
        );
        // A valid file named by a path that escapes the bundle root is rejected.
        assert_eq!(
            inspect(
                &html,
                "index.html",
                &["index.html", "shared.js", "assets/mark.svg"]
            ),
            Err(ContractError::Invalid(
                "Only local bundle dependencies are supported".into()
            ))
        );
        // Nested target that normalizes through `.` segments still matches.
        let nested = format!(r#"{ROOT}<img src="./a/./b/../mark.svg">"#);
        assert!(inspect(&nested, "scenes/a.html", &["scenes/a/mark.svg"]).is_ok());
    }

    #[test]
    fn rejects_timing_attributes_that_are_empty_non_finite_or_negative() {
        for attribute in ["data-start", "data-duration", "data-end"] {
            for value in ["NaN", "Infinity", "-Infinity", "-1", "", "   ", "1e999"] {
                let html = format!(r#"{ROOT}<span {attribute}="{value}"></span>"#);
                assert_eq!(
                    inspect(&html, "index.html", &["index.html"]),
                    Err(ContractError::Invalid(
                        "Composition timing must be finite".into()
                    )),
                    "attr {attribute}, value {value:?}"
                );
            }
        }
        let html =
            format!(r#"{ROOT}<span data-start=" 0 " data-duration="1.5" data-end="5"></span>"#);
        assert!(inspect(&html, "index.html", &["index.html"]).is_ok());
    }

    #[test]
    fn rejects_invalid_root_dimensions_and_duration() {
        let valid = |width: &str, height: &str, seconds: &str| {
            format!(
                r#"<div data-composition-id="sample" data-width="{width}" data-height="{height}" data-duration="{seconds}"></div>"#
            )
        };
        for (width, height, seconds) in [
            ("1281", "720", "5"),        // odd width
            ("1280", "721", "5"),        // odd height
            ("1", "720", "5"),           // width < 2
            ("1280", "0", "5"),          // height < 2
            ("1921", "720", "5"),        // width > 1920
            ("1280", "1921", "5"),       // height > 1920
            ("1920", "1081", "5"),       // 2_075_520 pixels > limit
            ("1920", "1080", "0"),       // duration <= 0
            ("1920", "1080", "120.001"), // duration > 120
        ] {
            assert_eq!(
                inspect(&valid(width, height, seconds), "index.html", &[]),
                Err(ContractError::Invalid(
                    "Composition exceeds dimensions or duration limits".into()
                )),
                "width={width} height={height} seconds={seconds}"
            );
        }
        // Invalid durations on the root are rejected by the timing-attribute
        // rule before root limit validation (matching the TS error order).
        for seconds in ["-1", "NaN", "Infinity", ""] {
            assert_eq!(
                inspect(&valid("1920", "1080", seconds), "index.html", &[]),
                Err(ContractError::Invalid(
                    "Composition timing must be finite".into()
                ))
            );
        }
        assert_eq!(
            inspect(&valid("1280.5", "720", "5"), "index.html", &[]),
            Err(ContractError::Invalid(
                "Composition exceeds dimensions or duration limits".into()
            ))
        );
        assert_eq!(
            inspect(&valid("1280", "720", "120"), "index.html", &[]).unwrap(),
            Composition {
                width: 1280,
                height: 720,
                seconds: 120.0
            }
        );
        assert!(inspect(&valid("1920", "1080", "5"), "index.html", &[]).is_ok());
        // Custom limits are honored.
        let custom = Limits {
            max_pixels: 500_000,
            max_duration_seconds: 10.0,
        };
        assert_eq!(
            inspect_composition(
                &valid("1280", "720", "5"),
                "index.html",
                &paths(&[]),
                custom
            ),
            Err(ContractError::Invalid(
                "Composition exceeds dimensions or duration limits".into()
            ))
        );
        assert_eq!(
            inspect_composition(
                &valid("800", "600", "10.5"),
                "index.html",
                &paths(&[]),
                custom
            ),
            Err(ContractError::Invalid(
                "Composition exceeds dimensions or duration limits".into()
            ))
        );
        assert_eq!(
            inspect_composition(
                &valid("800", "600", "10"),
                "index.html",
                &paths(&[]),
                custom
            )
            .unwrap(),
            Composition {
                width: 800,
                height: 600,
                seconds: 10.0
            }
        );
    }

    #[test]
    fn uses_first_qualifying_root_in_document_order_but_validates_rest() {
        let html = format!(
            r#"<div data-composition-id="first" data-width="640" data-height="360" data-duration="2"></div>{ROOT}<img src="https://example.com/x.png">"#
        );
        assert_eq!(
            inspect(&html, "index.html", &[]),
            Err(ContractError::Invalid(
                "Only local bundle dependencies are supported".into()
            ))
        );
        let html = format!(
            r#"<div data-composition-id="first" data-width="640" data-height="360" data-duration="2"></div>{ROOT}"#
        );
        assert_eq!(
            inspect(&html, "index.html", &[]).unwrap(),
            Composition {
                width: 640,
                height: 360,
                seconds: 2.0
            }
        );
    }

    #[test]
    fn normalizes_relative_paths_without_escaping_bundle_root() {
        assert_eq!(
            normalize_relative("scenes", "./assets/mark.svg").as_deref(),
            Some("scenes/assets/mark.svg")
        );
        assert_eq!(
            normalize_relative("scenes", "./assets/./../assets/mark.svg").as_deref(),
            Some("scenes/assets/mark.svg")
        );
        assert_eq!(normalize_relative("a/b", "../c").as_deref(), Some("a/c"));
        assert_eq!(normalize_relative("a/b", "../../c").as_deref(), Some("c"));
        assert_eq!(
            normalize_relative(".", "./assets/mark.svg").as_deref(),
            Some("assets/mark.svg")
        );
        assert_eq!(
            normalize_relative("scenes", "a/..").as_deref(),
            Some("scenes")
        );
        assert_eq!(
            normalize_relative("scenes", "a/b/../c.js").as_deref(),
            Some("scenes/a/c.js")
        );
        assert_eq!(
            normalize_relative("scenes", "./assets/../mark.svg").as_deref(),
            Some("scenes/mark.svg")
        );
        assert_eq!(
            normalize_relative("a/b/c", "../../mark.svg").as_deref(),
            Some("a/mark.svg")
        );
        assert_eq!(
            normalize_relative("a/b/c", "../../../mark.svg").as_deref(),
            Some("mark.svg")
        );
        assert_eq!(normalize_relative(".", "a//b").as_deref(), Some("a/b"));
        assert_eq!(normalize_relative("scenes", "../../c"), None);
        assert_eq!(normalize_relative("scenes", "/etc/passwd"), None);
        assert_eq!(normalize_relative("/", "etx"), None);
        assert_eq!(normalize_relative(".", "."), None);
    }

    #[test]
    fn rejects_escapes_and_invalid_resolved_paths_even_when_present_in_set() {
        for (path, href, files) in [
            (
                "index.html",
                "../secret.txt",
                vec!["index.html", "secret.txt"],
            ),
            (
                "scenes/a.html",
                "../../secret.txt",
                vec!["scenes/a.html", "secret.txt"],
            ),
            (
                "scenes/a.html",
                "bad name.svg",
                vec!["scenes/a.html", "scenes/bad name.svg"],
            ),
            (
                "scenes/a.html",
                "assets/",
                vec!["scenes/a.html", "scenes/assets/"],
            ),
            (
                "scenes/a.html",
                "CON.svg",
                vec!["scenes/a.html", "scenes/CON.svg"],
            ),
            ("scenes/a.html", "./", vec!["scenes/a.html", "scenes/"]),
        ] {
            let html = format!(r#"{ROOT}<img src="{href}">"#);
            assert_eq!(
                inspect(&html, path, &files),
                Err(ContractError::Invalid(
                    "Only local bundle dependencies are supported".into()
                )),
                "path={path} href={href}"
            );
        }
    }

    #[test]
    fn data_media_prefix_requires_slash_after_kind() {
        for href in [
            "data:image",
            "data:imagex/png",
            "data:text/html,<b>x</b>",
            "data:",
        ] {
            let html = format!(r#"{ROOT}<img src="{href}">"#);
            assert_eq!(
                inspect(&html, "index.html", &[]),
                Err(ContractError::Invalid(
                    "Only local bundle dependencies are supported".into()
                )),
                "href={href}"
            );
        }
        let html = format!(
            r#"{ROOT}<img src="data:image/svg+xml;base64,AAAA"><video poster="data:video/webm;base64,AAAA"></video>"#
        );
        assert!(inspect(&html, "index.html", &[]).is_ok());
    }

    #[test]
    fn rejects_non_whole_or_out_of_range_dimensions_and_missing_duration() {
        for (width, height, seconds) in [
            ("1280.5", "720", "5"),
            ("1280", "720.5", "5"),
            ("-1280", "720", "5"),
            ("99999999999", "720", "5"),
            ("1e30", "720", "5"),
            ("abc", "720", "5"),
            ("1280", "abc", "5"),
        ] {
            let html = format!(
                r#"<div data-composition-id="x" data-width="{width}" data-height="{height}" data-duration="{seconds}"></div>"#
            );
            assert_eq!(
                inspect(&html, "index.html", &[]),
                Err(ContractError::Invalid(
                    "Composition exceeds dimensions or duration limits".into()
                )),
                "width={width} height={height}"
            );
        }
        for html in [
            r#"<div data-composition-id="x" data-width="1280" data-height="720"></div>"#,
            r#"<div data-composition-id="x" data-width="1280" data-height="720" data-duration="0"></div>"#,
        ] {
            assert_eq!(
                inspect(html, "index.html", &[]),
                Err(ContractError::Invalid(
                    "Composition exceeds dimensions or duration limits".into()
                )),
                "html={html}"
            );
        }
        // A non-finite root duration is caught by the timing-attribute rule.
        assert_eq!(
            inspect(
                r#"<div data-composition-id="x" data-width="1280" data-height="720" data-duration="NaN"></div>"#,
                "index.html",
                &[]
            ),
            Err(ContractError::Invalid(
                "Composition timing must be finite".into()
            ))
        );
    }

    #[test]
    fn root_selection_requires_non_empty_composition_id_and_document_order_across_levels() {
        let html = r#"<div data-composition-id="outer" data-width="640" data-height="360" data-duration="3"><div data-composition-id="inner" data-width="320" data-height="180" data-duration="2"></div></div><div data-composition-id="later" data-width="1280" data-height="720" data-duration="5"></div>"#;
        assert_eq!(
            inspect(html, "index.html", &[]).unwrap(),
            Composition {
                width: 640,
                height: 360,
                seconds: 3.0
            }
        );
        let html = r#"<i data-composition-id="" data-width="640" data-height="360" data-duration="3"></i><i data-composition-id="no-height" data-width="640"></i><i data-composition-id="no-duration" data-width="640" data-height="360"></i>"#;
        assert_eq!(
            inspect(html, "index.html", &[]),
            Err(ContractError::Invalid(
                "Composition exceeds dimensions or duration limits".into()
            ))
        );
        let html = r#"<i data-composition-id="" data-width="640" data-height="360" data-duration="3"></i><i data-composition-id="ok" data-width="640" data-height="360" data-duration="3"></i>"#;
        assert_eq!(
            inspect(html, "index.html", &[]).unwrap(),
            Composition {
                width: 640,
                height: 360,
                seconds: 3.0
            }
        );
    }

    #[test]
    fn requires_root_to_qualify_and_allows_whitespace_numbers_and_positive_infinity_default_limit()
    {
        // The root qualifies only with data-composition-id plus data-width and data-height.
        assert!(inspect(r#"<i data-width="1"></i>"#, "index.html", &[]).is_err());
        let html = r#"<div data-composition-id="sample" data-width=" 1280 " data-height=" 720 " data-duration=" 5 "></div>"#;
        assert_eq!(
            inspect(html, "index.html", &[]).unwrap(),
            Composition {
                width: 1280,
                height: 720,
                seconds: 5.0
            }
        );
    }
}
