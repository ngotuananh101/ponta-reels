use super::{js_trim, required_nullable, validate_model, validate_source_text, ProviderChoice};
use crate::error::{AppError, AppResult};
use regex::Regex;
use serde::{de::Error, ser::SerializeMap, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};
use uuid::{Uuid, Variant};

pub const AI_WIRE_BYTES: usize = 8 * 1024 * 1024;
pub const PROBE_TIMEOUT_MS: i64 = 25_000;
pub const AI_RUN_TIMEOUT_MS: i64 = 120_000;
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

fn valid_id(s: &str) -> bool {
    s.len() == 36
        && Uuid::parse_str(s)
            .is_ok_and(|id| id.get_version_num() == 4 && id.get_variant() == Variant::RFC4122)
}
fn valid_prompt(s: &str) -> bool {
    s.len() <= 8192 && !js_trim(s).is_empty() && !s.contains('\0')
}
fn valid_path(s: &str) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= 512
}

pub struct AiRunInput {
    pub base_revision_id: String,
    pub provider_id: String,
    pub config_version: i64,
    pub prompt: String,
}
pub fn parse_ai_run_input(value: &Value) -> AppResult<AiRunInput> {
    let invalid = || AppError::new("INVALID_REQUEST", "Invalid AI run input");
    let obj = value
        .as_object()
        .filter(|m| m.len() == 4)
        .ok_or_else(invalid)?;
    let id = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| valid_id(s))
            .map(str::to_owned)
            .ok_or_else(invalid)
    };
    let config_version = value["configVersion"]
        .as_i64()
        .filter(|n| (1..=i32::MAX as i64).contains(n))
        .ok_or_else(invalid)?;
    let prompt = value["prompt"]
        .as_str()
        .filter(|s| valid_prompt(s))
        .ok_or_else(invalid)?;
    Ok(AiRunInput {
        base_revision_id: id("baseRevisionId")?,
        provider_id: id("providerId")?,
        config_version,
        prompt: prompt.into(),
    })
}
pub fn validate_idempotency_key(key: &str) -> AppResult<()> {
    if !(1..=128).contains(&key.len())
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    {
        return Err(AppError::new("INVALID_REQUEST", "Invalid idempotency key"));
    }
    Ok(())
}

fn counter<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let n = Option::<i64>::deserialize(d)?;
    if n.is_some_and(|v| !(0..=MAX_SAFE_INT).contains(&v)) {
        return Err(D::Error::custom("Invalid usage counter"));
    }
    Ok(n)
}
fn cost<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    let n = Option::<f64>::deserialize(d)?;
    if n.is_some_and(|v| !v.is_finite() || v < 0.) {
        return Err(D::Error::custom("Invalid cost"));
    }
    Ok(n)
}
wire_object!(AiUsage);
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[serde(remote = "Self")]
pub struct AiUsage {
    #[serde(deserialize_with = "counter")]
    pub input_tokens: Option<i64>,
    #[serde(deserialize_with = "counter")]
    pub output_tokens: Option<i64>,
    #[serde(deserialize_with = "cost")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(deserialize_with = "counter")]
    pub duration_ms: Option<i64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiRunState {
    Queued,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiPhase {
    Queued,
    Editing,
    Validating,
    Done,
}
wire_object!(AiRunView);
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[serde(remote = "Self")]
pub struct AiRunView {
    pub id: String,
    pub base_revision_id: String,
    pub provider: ProviderChoice,
    pub prompt: String,
    pub state: AiRunState,
    pub phase: AiPhase,
    pub sequence: i64,
    #[serde(deserialize_with = "required_nullable")]
    pub error_code: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub candidate_id: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub applied_revision_id: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub usage: Option<AiUsage>,
}

fn model<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    validate_model(&String::deserialize(d)?).map_err(|_| D::Error::custom("Invalid model"))
}
fn deadline<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let n = i64::deserialize(d)?;
    (1..=MAX_SAFE_INT)
        .contains(&n)
        .then_some(n)
        .ok_or_else(|| D::Error::custom("Invalid deadline"))
}
fn prompt<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let s = String::deserialize(d)?;
    valid_prompt(&s)
        .then_some(s)
        .ok_or_else(|| D::Error::custom("Invalid prompt"))
}
fn sources<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    let files = BTreeMap::<String, String>::deserialize(d)?;
    if !files
        .iter()
        .all(|(path, text)| valid_path(path) && validate_source_text(text).is_ok())
    {
        return Err(D::Error::custom("Invalid sources"));
    }
    Ok(files)
}
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AgentTask {
    Probe {
        #[serde(deserialize_with = "model")]
        model: String,
        #[serde(deserialize_with = "deadline")]
        deadline_ms: i64,
    },
    Edit {
        #[serde(deserialize_with = "model")]
        model: String,
        #[serde(deserialize_with = "deadline")]
        deadline_ms: i64,
        #[serde(deserialize_with = "prompt")]
        prompt: String,
        #[serde(deserialize_with = "sources")]
        sources: BTreeMap<String, String>,
    },
}

#[derive(Clone, PartialEq)]
pub enum AgentResult {
    Success {
        delta: Option<BTreeMap<String, Option<String>>>,
        usage: Option<AiUsage>,
    },
    Failure {
        code: String,
    },
}
// Internally tagged serde enums use strings, but this protocol uses JSON booleans.
impl Serialize for AgentResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Success { delta, usage } => {
                map.serialize_entry("ok", &true)?;
                if let Some(files) = delta {
                    map.serialize_entry("delta", files)?;
                }
                map.serialize_entry("usage", usage)?;
            }
            Self::Failure { code } => {
                map.serialize_entry("ok", &false)?;
                map.serialize_entry("code", code)?;
            }
        }
        map.end()
    }
}
impl<'de> Deserialize<'de> for AgentResult {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut obj = serde_json::Map::deserialize(d)?;
        let invalid = || D::Error::custom("Invalid agent result");
        let result = match obj.remove("ok") {
            Some(Value::Bool(true)) => {
                let usage = serde_json::from_value(obj.remove("usage").ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                let delta = obj
                    .remove("delta")
                    .map(serde_json::from_value::<BTreeMap<String, Option<String>>>)
                    .transpose()
                    .map_err(|_| invalid())?;
                if let Some(files) = &delta {
                    for (path, text) in files {
                        if !valid_path(path)
                            || text
                                .as_deref()
                                .is_some_and(|s| validate_source_text(s).is_err())
                        {
                            return Err(invalid());
                        }
                    }
                }
                Self::Success { usage, delta }
            }
            Some(Value::Bool(false)) => {
                let Some(Value::String(code)) = obj.remove("code") else {
                    return Err(invalid());
                };
                if !matches!(
                    code.as_str(),
                    "AGENT_FAILED"
                        | "TIMEOUT"
                        | "PROJECT_UNAVAILABLE"
                        | "PROVIDER_CHANGED"
                        | "INVALID_CANDIDATE"
                        | "ATTEMPT_LOST"
                        | "ACTOR_FORBIDDEN"
                ) {
                    return Err(invalid());
                }
                Self::Failure { code }
            }
            _ => return Err(invalid()),
        };
        if !obj.is_empty() {
            return Err(invalid());
        }
        Ok(result)
    }
}

#[allow(
    clippy::result_unit_err,
    reason = "The wire contract intentionally hides all untrusted agent diagnostics"
)]
pub fn parse_agent_result(bytes: &[u8]) -> Result<AgentResult, ()> {
    if bytes.len() > AI_WIRE_BYTES {
        return Err(());
    }
    serde_json::from_slice(bytes).map_err(|_| ())
}

pub fn validate_probe_message(text: &str) -> Option<String> {
    static PROSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{M} .,'!()-]+$").unwrap());
    static HINT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)^(?:(?:missing|invalid|expired) (?:bearer token|authorization header)|(?:bearer token|authorization header) (?:is )?(?:required|missing|invalid|expired))\.?$").unwrap()
    });
    // JS /iu word boundaries use ASCII word characters plus Unicode folds of those letters.
    static BLOCKED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\p{C}|\p{L}\.\p{L}|[a-z-]{24}|(?:^|[^a-z0-9_])(?:bearer|authorization|cookie|password|secret|prompt|stack|sk-|mcp-)").unwrap()
    });
    (text.encode_utf16().count() <= 200
        && PROSE.is_match(text)
        && (HINT.is_match(text) || !BLOCKED.is_match(text)))
    .then(|| text.to_owned())
}
fn message<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    validate_probe_message(&String::deserialize(d)?)
        .map(Some)
        .ok_or_else(|| D::Error::custom("Invalid probe message"))
}
fn status<'de, D: Deserializer<'de>>(d: D) -> Result<u16, D::Error> {
    let n = u16::deserialize(d)?;
    (100..=599)
        .contains(&n)
        .then_some(n)
        .ok_or_else(|| D::Error::custom("Invalid status"))
}
fn upstream<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ProbeResponse>, D::Error> {
    <ProbeResponse as Deserialize>::deserialize(d).map(Some)
}
wire_object!(ProbeResponse);
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(remote = "Self")]
pub struct ProbeResponse {
    #[serde(deserialize_with = "status")]
    pub status: u16,
    #[serde(
        default,
        deserialize_with = "message",
        skip_serializing_if = "Option::is_none"
    )]
    pub message: Option<String>,
}
wire_object!(ProbeStatus);
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
#[serde(remote = "Self")]
pub enum ProbeStatus {
    Verified {
        #[serde(deserialize_with = "verified")]
        verified: bool,
        #[serde(deserialize_with = "verified_code")]
        code: String,
    },
    Failed {
        #[serde(deserialize_with = "failed")]
        verified: bool,
        #[serde(deserialize_with = "failure_code")]
        code: String,
        #[serde(
            default,
            deserialize_with = "upstream",
            skip_serializing_if = "Option::is_none"
        )]
        upstream: Option<ProbeResponse>,
    },
}
fn verified<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    bool::deserialize(d)?
        .then_some(true)
        .ok_or_else(|| D::Error::custom("Expected true"))
}
fn failed<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    (!bool::deserialize(d)?)
        .then_some(false)
        .ok_or_else(|| D::Error::custom("Expected false"))
}
fn verified_code<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let code = String::deserialize(d)?;
    (code == "VERIFIED")
        .then_some(code)
        .ok_or_else(|| D::Error::custom("Invalid verification code"))
}
fn failure_code<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let code = String::deserialize(d)?;
    matches!(
        code.as_str(),
        "AUTH_FAILED" | "UNREACHABLE" | "INCOMPATIBLE" | "TIMEOUT"
    )
    .then_some(code)
    .ok_or_else(|| D::Error::custom("Invalid failure code"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn run_input_checks_wire_without_trimming_prompt() {
        let id = "93ab748b-9fa5-42ee-8f2b-7cc68bf4364a";
        let v = json!({"baseRevisionId":id,"providerId":id,"prompt":" raw \n","configVersion":2147483647});
        assert_eq!(parse_ai_run_input(&v).unwrap().prompt, " raw \n");
        for (key, bad) in [
            ("baseRevisionId", json!("bad")),
            ("providerId", json!(id.replace('-', ""))),
            ("providerId", json!(id.replace("42ee", "12ee"))),
            ("configVersion", json!(0)),
            ("configVersion", json!(2147483648_i64)),
            ("prompt", json!(" \u{feff}")),
            ("prompt", json!("x\0")),
            ("extra", json!(true)),
        ] {
            let mut input = v.clone();
            input[key] = bad;
            assert!(parse_ai_run_input(&input).is_err());
        }
        let mut input = v;
        for n in [4096, 4097] {
            input["prompt"] = json!("é".repeat(n));
            assert_eq!(parse_ai_run_input(&input).is_ok(), n == 4096);
        }
    }
    #[test]
    fn idempotency_ascii_only() {
        assert!(validate_idempotency_key(&"A-z0_.:x".repeat(16)).is_ok());
        for bad in ["", "a/", "é", "a\n", &"x".repeat(129)] {
            assert!(validate_idempotency_key(bad).is_err());
        }
    }
    #[test]
    fn tasks_are_strict() {
        let mut v = json!({"kind":"edit","model":"m","prompt":" raw ","deadlineMs":1,"sources":{"file":"text"}});
        let task: AgentTask = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(task).unwrap(), v);
        for (key, bad) in [
            ("model", json!("\tm")),
            ("prompt", json!(" ")),
            ("sources", json!({"":"x"})),
            ("deadlineMs", json!(0)),
            ("unknown", json!(1)),
        ] {
            let mut input = v.clone();
            input[key] = bad;
            assert!(serde_json::from_value::<AgentTask>(input).is_err());
        }
        v["kind"] = json!("probe");
        assert!(serde_json::from_value::<AgentTask>(v).is_err());
    }
    fn parse(v: Value) -> Result<AgentResult, ()> {
        parse_agent_result(&serde_json::to_vec(&v).unwrap())
    }
    #[test]
    fn boolean_result_round_trip() {
        for v in [
            json!({"ok":true,"usage":null}),
            json!({"ok":true,"usage":{"inputTokens":null,"outputTokens":2,"estimatedCostUsd":0.1,"durationMs":0},"delta":{"gone":null,"file":"text"}}),
            json!({"ok":false,"code":"ATTEMPT_LOST"}),
        ] {
            assert_eq!(serde_json::to_value(parse(v.clone()).unwrap()).unwrap(), v);
        }
    }
    #[test]
    fn result_rejects_invalid_shapes_and_limits() {
        for v in [
            json!({"ok":"true","usage":null}),
            json!({"ok":true}),
            json!({"ok":true,"usage":null,"delta":null}),
            json!({"ok":false,"code":"OTHER"}),
            json!({"ok":false,"code":"TIMEOUT","extra":1}),
            json!({"ok":true,"usage":null,"code":"TIMEOUT"}),
            json!({"ok":true,"usage":{}}),
        ] {
            assert!(parse(v).is_err());
        }
        for delta in [
            json!({"":null}),
            json!({("𐐀".repeat(257)):null}),
            json!({"file":"x\0"}),
            json!({"file":"𐐀".repeat(256001)}),
        ] {
            assert!(parse(json!({"ok":true,"usage":null,"delta":delta})).is_err());
        }
        for (k, n) in [
            ("inputTokens", json!(-1)),
            ("outputTokens", json!(0.5)),
            ("estimatedCostUsd", json!(-0.1)),
            ("durationMs", json!(9007199254740992_i64)),
            ("extra", Value::Null),
        ] {
            let mut usage = json!({"inputTokens":null,"outputTokens":null,"estimatedCostUsd":null,"durationMs":null});
            usage[k] = n;
            assert!(parse(json!({"ok":true,"usage":usage})).is_err());
        }
        let mut bytes = br#"{"ok":true,"usage":null}"#.to_vec();
        bytes.resize(AI_WIRE_BYTES + 1, b' ');
        assert!(parse_agent_result(&bytes).is_err());
    }
    #[test]
    fn probe_message_filters() {
        for text in [
            "Missing bearer token.",
            "Authorization header is required",
            "Model access denied.",
            "Acce\u{301}s refusé.",
        ] {
            assert_eq!(validate_probe_message(text).as_deref(), Some(text));
        }
        for text in [
            "sk-abc",
            "bearer token leaked",
            "Authorization required.",
            "mcp-key",
            "example.org",
            "Bad\n",
            "cookie",
            "stacktrace",
            "",
            "abcdefghijklmnopqrstuvwx",
            &"𐐀".repeat(101),
        ] {
            assert!(validate_probe_message(text).is_none());
        }
    }
    #[test]
    fn usage_and_upstream_require_objects() {
        assert!(parse(json!({"ok":true,"usage":[null,null,null,null]})).is_err());
        assert!(serde_json::from_value::<ProbeStatus>(
            json!({"verified":false,"code":"TIMEOUT","upstream":[500,"Denied"]})
        )
        .is_err());
    }
    #[test]
    fn run_view_requires_raw_prompt_and_preserves_whitespace() {
        let raw = " \t café \r\n  ";
        let mut v = json!({"id":"id","baseRevisionId":"base","provider":{"id":"provider","configVersion":1,"label":"name","kind":"claude_api","model":"m","recipient":"host","isDefault":false},"prompt":raw,"state":"cancelling","phase":"editing","sequence":1,"errorCode":null,"candidateId":null,"appliedRevisionId":null,"usage":null});
        let view: AiRunView = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(view).unwrap(), v);
        v["prompt"] = Value::Null;
        assert!(serde_json::from_value::<AiRunView>(v.clone()).is_err());
        v.as_object_mut().unwrap().remove("prompt");
        assert!(serde_json::from_value::<AiRunView>(v).is_err());
    }
    #[test]
    fn positional_arrays_are_not_wire_objects() {
        assert!(serde_json::from_value::<AiUsage>(json!([null, null, null, null])).is_err());
        assert!(serde_json::from_value::<ProbeStatus>(json!([true, "VERIFIED"])).is_err());
        assert!(serde_json::from_value::<ProbeResponse>(json!([500, "Denied"])).is_err());
        assert!(serde_json::from_value::<ProviderChoice>(json!([
            "id",
            1,
            "name",
            "claude_api",
            "m",
            "host",
            true
        ]))
        .is_err());
    }
    #[test]
    fn strict_probe_status() {
        let status = ProbeStatus::Verified {
            verified: true,
            code: "VERIFIED".into(),
        };
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!({"verified":true,"code":"VERIFIED"})
        );
        for v in [
            json!({"verified":false,"code":"VERIFIED"}),
            json!({"verified":true,"code":"AUTH_FAILED"}),
            json!({"verified":false,"code":"TIMEOUT","upstream":null}),
            json!({"verified":false,"code":"TIMEOUT","upstream":{"status":500,"message":"secret"}}),
        ] {
            assert!(serde_json::from_value::<ProbeStatus>(v).is_err());
        }
    }
}
