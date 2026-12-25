use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, String>>,
}

impl AppError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            fields: None,
        }
    }

    pub fn field(code: &str, message: &str, field: &str, field_code: &str) -> Self {
        let mut fields = BTreeMap::new();
        fields.insert(field.to_string(), field_code.to_string());
        Self {
            code: code.to_string(),
            message: message.to_string(),
            fields: Some(fields),
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AppError {}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_error_new_serializes_without_fields() {
        assert_eq!(
            serde_json::to_value(AppError::new("NOT_FOUND", "Project not found")).unwrap(),
            json!({"code":"NOT_FOUND","message":"Project not found"})
        );
    }

    #[test]
    fn app_error_field_serializes_with_fields() {
        let err = AppError::field(
            "REPLACE_CREDENTIAL",
            "Credentials required",
            "secret",
            "REPLACE_CREDENTIAL",
        );
        assert_eq!(
            serde_json::to_value(err).unwrap()["fields"]["secret"],
            "REPLACE_CREDENTIAL"
        );
    }
}
