use super::*;
use crate::contracts::Composition;
use serde_json::Value;
use sha2::{Digest, Sha256};
#[derive(Debug)]
pub struct OutputInfo {
    pub sha256: String,
    pub bytes: u64,
    pub duration_ms: i64,
}

pub(super) fn duration_ms(
    v: &Value,
    params: &RenderParameters,
    c: Composition,
) -> Result<i64, &'static str> {
    let format = &v["format"];
    let seconds: f64 = format["duration"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(FAILED)?;
    if !format["format_name"]
        .as_str()
        .is_some_and(|s| s.split(',').any(|f| f == "mp4"))
        || !seconds.is_finite()
        || seconds <= 0.
        || (seconds - c.seconds).abs() > 1. / f64::from(params.fps()) + 0.001
    {
        return Err(FAILED);
    }
    let mut video = false;
    for s in v["streams"].as_array().ok_or(FAILED)? {
        if s["codec_type"] == "audio" && s["codec_name"] == "aac" {
            continue;
        }
        if video
            || s["codec_type"] != "video"
            || s["codec_name"] != "h264"
            || s["width"] != c.width
            || s["height"] != c.height
        {
            return Err(FAILED);
        }
        let (a, b) = s["avg_frame_rate"]
            .as_str()
            .and_then(|s| s.split_once('/'))
            .ok_or(FAILED)?;
        let num = a.parse::<u64>().map_err(|_| FAILED)?;
        let den = b.parse::<u64>().map_err(|_| FAILED)?;
        if den == 0 || den.checked_mul(params.fps().into()) != Some(num) {
            return Err(FAILED);
        }
        video = true;
    }
    video
        .then_some((seconds * 1000.).round() as i64)
        .ok_or(FAILED)
}
pub async fn verify_output(
    ffprobe: &Path,
    ffmpeg: &Path,
    path: &Path,
    params: &RenderParameters,
    c: Composition,
) -> Result<OutputInfo, &'static str> {
    let meta = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|_| FAILED)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(FAILED);
    }
    if meta.len() > MAX_OUTPUT_BYTES {
        return Err("OUTPUT_TOO_LARGE");
    }
    let mut probe = Command::new(ffprobe);
    probe
        .env_clear()
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(path);
    let bytes = execute(&mut probe, true, &|_| {}).await?;
    let duration_ms = duration_ms(
        &serde_json::from_slice(&bytes).map_err(|_| FAILED)?,
        params,
        c,
    )?;
    let mut decode = Command::new(ffmpeg);
    decode
        .env_clear()
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(path)
        .args(["-map", "0:v:0", "-map", "0:a?", "-f", "null", "-"]);
    execute(&mut decode, false, &|_| {}).await?;
    let mut file = tokio::fs::File::open(path).await.map_err(|_| FAILED)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 65536];
    let mut bytes = 0;
    loop {
        let n = file.read(&mut buf).await.map_err(|_| FAILED)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if bytes > MAX_OUTPUT_BYTES {
            return Err("OUTPUT_TOO_LARGE");
        }
        hash.update(&buf[..n]);
    }
    if bytes != meta.len() {
        return Err(FAILED);
    }
    Ok(OutputInfo {
        sha256: hex::encode(hash.finalize()),
        bytes,
        duration_ms,
    })
}
