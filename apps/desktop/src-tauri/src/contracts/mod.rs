// Serde's derived structs also accept positional arrays. Use remote derives to
// keep the normal field rules but require a JSON object at each view boundary.
macro_rules! wire_object {
    ($name:ident) => {
        impl serde::Serialize for $name {
            fn serialize<S:serde::Serializer>(&self,s:S)->Result<S::Ok,S::Error>{
                $name::serialize(self,s)
            }
        }
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D:serde::Deserializer<'de>>(d:D)->Result<Self,D::Error>{
                let map=<serde_json::Map<String,serde_json::Value> as serde::Deserialize>::deserialize(d)?;
                $name::deserialize(serde_json::Value::Object(map)).map_err(|_|serde::de::Error::custom(concat!("Invalid ",stringify!($name))))
            }
        }
    };
}

pub mod ai;
pub mod ai_candidate;
pub mod composition;
pub mod error;
pub mod manifest;
pub mod providers;
mod render;
pub mod source_policy;
pub use render::RenderParameters;

pub use ai_candidate::{build_ai_candidate, read_editable_sources, BuiltCandidate, SourceChange};
pub use composition::{inspect_composition, normalize_relative, Composition, Limits};
pub use error::ContractError;
pub use manifest::{
    create_manifest, sha256_hex, validate_path, verify_manifest, Manifest, ManifestFile,
    MAX_BLOB_BYTES,
};
pub use source_policy::{
    build_source_manifest, is_editable_source, validate_source_text, MAX_BUNDLE_BYTES,
    MAX_SOURCE_BYTES, MAX_SOURCE_TEXT,
};

pub use ai::{
    parse_agent_result, parse_ai_run_input, validate_idempotency_key, validate_probe_message,
    AgentResult, AgentTask, AiPhase, AiRunInput, AiRunState, AiRunView, AiUsage, ProbeResponse,
    ProbeStatus, AI_RUN_TIMEOUT_MS, AI_WIRE_BYTES, PROBE_TIMEOUT_MS,
};
pub use providers::{
    normalize_gateway_base, parse_create_provider, parse_update_provider, validate_label,
    validate_model, validate_secret, AuthHeader, CreateProvider, ProviderChoice, ProviderKind,
    ProviderPatch, ProviderSettings, CLAUDE_ORIGIN,
};

// A custom deserializer makes serde distinguish missing fields from explicit nulls.
fn required_nullable<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    serde::Deserialize::deserialize(d)
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}
