use super::{js_trim, required_nullable};
use crate::error::{AppError, AppResult};
use regex::Regex;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fmt, sync::LazyLock};

pub const CLAUDE_ORIGIN: &str = "https://api.anthropic.com";

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    ClaudeApi,
    AnthropicGateway,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthHeader {
    XApiKey,
    Bearer,
}

#[allow(
    clippy::result_unit_err,
    reason = "Provider parsers map opaque validation failures to fixed field codes"
)]
pub fn normalize_gateway_base(raw: &str) -> Result<String, ()> {
    static SHAPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u:^https://)[^/?#@]+(?:/[a-zA-Z0-9_./~-]*)?$").unwrap());
    let raw = js_trim(raw);
    if raw.encode_utf16().count() > 512 || !SHAPE.is_match(raw) {
        return Err(());
    }
    let url = Url::parse(raw).map_err(|_| ())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return Err(());
    }
    let base = url.as_str().trim_end_matches('/');
    if base.encode_utf16().count() > 512 || base.to_ascii_lowercase().ends_with("/v1/messages") {
        return Err(());
    }
    Ok(base.into())
}

#[allow(
    clippy::result_unit_err,
    reason = "Provider parsers map opaque validation failures to fixed field codes"
)]
pub fn validate_model(raw: &str) -> Result<String, ()> {
    let model = js_trim(raw);
    if model.is_empty() || raw.encode_utf16().count() > 160 || raw.chars().any(char::is_control) {
        return Err(());
    }
    Ok(model.into())
}

#[allow(
    clippy::result_unit_err,
    reason = "Provider parsers map opaque validation failures to fixed field codes"
)]
pub fn validate_label(raw: &str) -> Result<String, ()> {
    let label = js_trim(raw);
    if label.is_empty() || label.encode_utf16().count() > 100 {
        return Err(());
    }
    Ok(label.into())
}

#[allow(
    clippy::result_unit_err,
    reason = "Provider parsers map opaque validation failures to fixed field codes"
)]
pub fn validate_secret(raw: &str) -> Result<String, ()> {
    if !(1..=4096).contains(&raw.len()) || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(());
    }
    Ok(raw.into())
}

pub struct CreateProvider {
    pub label: String,
    pub model: String,
    pub secret: String,
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    pub auth_header: Option<AuthHeader>,
}
#[derive(Default)]
pub struct ProviderPatch {
    pub label: Option<String>,
    pub model: Option<String>,
    pub secret: Option<String>,
    pub kind: Option<ProviderKind>,
    pub base_url: Option<Option<String>>,
    pub auth_header: Option<AuthHeader>,
    pub enabled: Option<bool>,
}
impl fmt::Debug for CreateProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CreateProvider [redacted]")
    }
}
impl fmt::Debug for ProviderPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProviderPatch [redacted]")
    }
}

fn invalid() -> AppError {
    AppError::new("INVALID_REQUEST", "Invalid connection settings")
}

fn parse_fields(value: &Value, create: bool) -> AppResult<ProviderPatch> {
    let obj = value.as_object().ok_or_else(invalid)?;
    let kind = match value["kind"].as_str() {
        Some("claude_api") => Some(ProviderKind::ClaudeApi),
        Some("anthropic_gateway") => Some(ProviderKind::AnthropicGateway),
        _ => None,
    };
    let gateway = kind == Some(ProviderKind::AnthropicGateway);
    let valid_key = |key: &str| match key {
        "label" | "model" | "secret" | "kind" => true,
        "baseUrl" | "authHeader" => !create || gateway,
        "enabled" => !create,
        _ => false,
    };
    let patch = ProviderPatch {
        kind,
        label: value["label"].as_str().and_then(|s| validate_label(s).ok()),
        model: value["model"].as_str().and_then(|s| validate_model(s).ok()),
        secret: value["secret"]
            .as_str()
            .and_then(|s| validate_secret(s).ok()),
        auth_header: match value["authHeader"].as_str() {
            Some("bearer") => Some(AuthHeader::Bearer),
            Some("x-api-key") => Some(AuthHeader::XApiKey),
            _ => None,
        },
        base_url: match obj.get("baseUrl") {
            Some(Value::Null) if !create => Some(None),
            Some(Value::String(s)) => normalize_gateway_base(s).ok().map(Some),
            _ => None,
        },
        enabled: value["enabled"].as_bool(),
    };
    let mut errors = BTreeMap::new();
    for (name, valid, code) in [
        ("kind", patch.kind.is_some(), "INVALID_KIND"),
        ("label", patch.label.is_some(), "INVALID_LABEL"),
        ("model", patch.model.is_some(), "INVALID_MODEL"),
        ("secret", patch.secret.is_some(), "INVALID_CREDENTIAL"),
        ("baseUrl", patch.base_url.is_some(), "PUBLIC_HTTPS_REQUIRED"),
        ("authHeader", patch.auth_header.is_some(), "INVALID_AUTH"),
        ("enabled", patch.enabled.is_some(), "INVALID_CONNECTION"),
    ] {
        if valid_key(name) && !valid && (create || obj.contains_key(name)) {
            errors.insert(name.to_owned(), code.to_owned());
        }
    }
    if obj.is_empty() || obj.keys().any(|k| !valid_key(k)) || !errors.is_empty() {
        let mut e = invalid();
        e.fields = (!errors.is_empty()).then_some(errors);
        return Err(e);
    }
    Ok(patch)
}

pub fn parse_create_provider(value: &Value) -> AppResult<CreateProvider> {
    let p = parse_fields(value, true)?;
    Ok(CreateProvider {
        label: p.label.ok_or_else(invalid)?,
        model: p.model.ok_or_else(invalid)?,
        secret: p.secret.ok_or_else(invalid)?,
        kind: p.kind.ok_or_else(invalid)?,
        base_url: p.base_url.flatten(),
        auth_header: p.auth_header,
    })
}
pub fn parse_update_provider(value: &Value) -> AppResult<ProviderPatch> {
    parse_fields(value, false)
}

wire_object!(ProviderChoice);
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[serde(remote = "Self")]
pub struct ProviderChoice {
    pub id: String,
    pub config_version: i64,
    pub label: String,
    pub kind: ProviderKind,
    pub model: String,
    pub recipient: String,
    pub is_default: bool,
}
wire_object!(ProviderSettings);
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[serde(remote = "Self")]
pub struct ProviderSettings {
    pub id: String,
    pub config_version: i64,
    pub label: String,
    pub kind: ProviderKind,
    pub model: String,
    pub recipient: String,
    pub is_default: bool,
    pub enabled: bool,
    pub verified: bool,
    pub has_secret: bool,
    #[serde(deserialize_with = "required_nullable")]
    pub base_url: Option<String>,
    pub auth_header: AuthHeader,
    #[serde(deserialize_with = "required_nullable")]
    pub last_test_code: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn gateway_syntax_and_normalization() {
        assert_eq!(
            normalize_gateway_base(" HTTPS://Example.COM:443/a/../Api/// ").unwrap(),
            "https://example.com/Api"
        );
        for raw in [
            "http://x",
            "https://x?",
            "https://x#",
            "https://user:pass@x",
            "https://x/V1/Messages///",
            "https://x:0",
            "https://x:65536",
            "https://x/a%20b",
            "https://x/é",
            &format!("https://x/{}", "a".repeat(503)),
        ] {
            assert!(normalize_gateway_base(raw).is_err());
        }
    }
    #[test]
    fn provider_text_limits() {
        assert_eq!(
            validate_model(" agentrouter/deepseek-v4.1-flash ").unwrap(),
            "agentrouter/deepseek-v4.1-flash"
        );
        for raw in [" ", "a\tb", "a\u{80}", &format!("{} ", "𐐀".repeat(80))] {
            assert!(validate_model(raw).is_err());
        }
        assert_eq!(validate_label(" \u{feff}name ").unwrap(), "name");
        assert!(validate_label("").is_err());
        assert!(validate_label(&"𐐀".repeat(50)).is_ok());
        assert!(validate_label(&"x".repeat(101)).is_err());
        assert!(validate_secret(&"!~".repeat(2048)).is_ok());
        for raw in ["", " space", "é", "a\n", "\x7f", &"a".repeat(4097)] {
            assert!(validate_secret(raw).is_err());
        }
    }
    #[test]
    fn strict_provider_variants_and_patch() {
        let mut value =
            json!({"kind":"claude_api","secret":"fixture-only","label":" Test ","model":" m "});
        let create = parse_create_provider(&value).unwrap();
        assert_eq!(create.label, "Test");
        assert!(!format!("{create:?}").contains("fixture-only"));
        value["unknown"] = json!(1);
        assert!(parse_create_provider(&value).is_err());
        value.as_object_mut().unwrap().remove("unknown");
        value["baseUrl"] = json!("https://EXAMPLE.org/");
        assert!(parse_create_provider(&value).is_err());
        value["kind"] = json!("anthropic_gateway");
        assert!(parse_create_provider(&value).is_err());
        value["authHeader"] = json!("x-api-key");
        assert_eq!(
            parse_create_provider(&value).unwrap().base_url.as_deref(),
            Some("https://example.org")
        );
        for bad in [
            json!({}),
            json!({"enabled":1}),
            json!({"model":null}),
            json!({"base_url":null}),
            json!(false),
        ] {
            assert!(parse_update_provider(&bad).is_err());
        }
        let patch =
            parse_update_provider(&json!({"secret":"fixture-only","enabled":false})).unwrap();
        assert_eq!(patch.base_url, None);
        assert!(!format!("{patch:?}").contains("fixture-only"));
        assert_eq!(
            parse_update_provider(&json!({"baseUrl":null}))
                .unwrap()
                .base_url,
            Some(None)
        );
    }
    #[test]
    fn safe_field_errors() {
        let error=parse_update_provider(&json!({"label":false,"kind":"bad","baseUrl":"http://x","model":"","authHeader":null,"secret":"fixture-only "})).unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            json!({"code":"INVALID_REQUEST","message":"Invalid connection settings","fields":{"label":"INVALID_LABEL","model":"INVALID_MODEL","kind":"INVALID_KIND","baseUrl":"PUBLIC_HTTPS_REQUIRED","authHeader":"INVALID_AUTH","secret":"INVALID_CREDENTIAL"}})
        );
    }
    #[test]
    fn settings_are_flat_and_require_nulls() {
        let mut v = json!({"id":"id","configVersion":1,"label":"label","kind":"claude_api","model":"model","recipient":"host","isDefault":true,"enabled":true,"verified":false,"hasSecret":true,"baseUrl":null,"authHeader":"bearer","lastTestCode":null});
        let settings: ProviderSettings = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(settings).unwrap(), v);
        v.as_object_mut().unwrap().remove("baseUrl");
        assert!(serde_json::from_value::<ProviderSettings>(v).is_err());
    }
}
