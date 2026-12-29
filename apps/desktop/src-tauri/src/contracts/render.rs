use serde::{Deserialize, Serialize};

wire_object!(RenderParameters);
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct RenderParameters {
    format: Format,
    #[serde(deserialize_with = "fps")]
    fps: u8,
    quality: Quality,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Mp4,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Quality {
    Draft,
    Standard,
    High,
}
fn fps<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    match u8::deserialize(d)? {
        n @ (24 | 25 | 30) => Ok(n),
        _ => Err(serde::de::Error::custom("Unsupported FPS")),
    }
}
impl RenderParameters {
    pub fn fps(&self) -> u8 {
        self.fps
    }
    pub fn quality(&self) -> &'static str {
        match self.quality {
            Quality::Draft => "draft",
            Quality::Standard => "standard",
            Quality::High => "high",
        }
    }
}
