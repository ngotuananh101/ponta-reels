pub mod ai_candidate;
pub mod composition;
pub mod error;
pub mod manifest;
pub mod source_policy;

pub use ai_candidate::{
    build_ai_candidate, read_editable_sources, BuiltCandidate, SourceChange,
};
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
