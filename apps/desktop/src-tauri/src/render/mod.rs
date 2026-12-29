mod jobs;
#[cfg(test)]
mod tests;
mod verify;
use crate::{
    contracts::RenderParameters,
    process::{spawn_in_session, ChildGuard},
    sidecars::{environment_test_override, node_relative},
};
pub use jobs::{RenderJobView, RenderService};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;
pub use verify::{verify_output, OutputInfo};

pub const RENDER_CONCURRENCY: usize = 1;
pub const RENDER_TIMEOUT_MS: i64 = 900_000;
pub const MAX_OUTPUT_BYTES: u64 = 268_435_456;
const FAILED: &str = "RENDER_FAILED";
const INVALID: &str = "INVALID_COMPOSITION";

#[derive(Clone)]
pub struct RenderLaunch {
    pub node: PathBuf,
    pub hyperframes_cli: PathBuf,
    pub browser: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub hyperframes_root: PathBuf,
    pub cache_dir: PathBuf,
    pub config_dir: PathBuf,
}
impl RenderLaunch {
    pub fn from_resources(root: &Path) -> Self {
        let binary = |name: &str| root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let hf = environment_test_override("PONTA_HYPERFRAMES_DIR")
            .unwrap_or_else(|| root.join("render/hyperframes"));
        Self {
            node: environment_test_override("PONTA_NODE_BIN")
                .unwrap_or_else(|| root.join("node").join(node_relative())),
            hyperframes_cli: hf.join("bin/hyperframes.mjs"),
            hyperframes_root: hf,
            browser: environment_test_override("PONTA_BROWSER_BIN")
                .unwrap_or_else(|| binary("browser/chrome-headless-shell")),
            ffmpeg: environment_test_override("PONTA_FFMPEG_BIN")
                .unwrap_or_else(|| binary("ffmpeg/ffmpeg")),
            ffprobe: environment_test_override("PONTA_FFPROBE_BIN")
                .unwrap_or_else(|| binary("ffmpeg/ffprobe")),
            cache_dir: std::env::temp_dir(),
            config_dir: std::env::temp_dir(),
        }
    }
    fn command(&self, dir: &Path, home: &Path, software: bool) -> Result<Command, &'static str> {
        let mut cmd = Command::new(&self.node);
        let path = std::env::join_paths(
            [&self.node, &self.ffmpeg, &self.ffprobe]
                .iter()
                .filter_map(|p| p.parent()),
        )
        .map_err(|_| FAILED)?;
        cmd.env_clear()
            .current_dir(dir)
            .arg(&self.hyperframes_cli)
            .env("PATH", path);
        for name in ["TMPDIR", "TEMP", "TMP", "HOME", "USERPROFILE"] {
            cmd.env(name, home);
        }
        for name in [
            "NO_COLOR",
            "HYPERFRAMES_NO_UPDATE_CHECK",
            "HYPERFRAMES_SKIP_SKILLS",
            "HYPERFRAMES_NO_AUTO_INSTALL",
            "HYPERFRAMES_NO_OPTIONAL_INSTALL",
            "HYPERFRAMES_NO_TELEMETRY",
            "DO_NOT_TRACK",
            "HYPERFRAMES_NO_ORPHAN_CLEANUP",
            "HYPERFRAMES_NO_CAPTURE_DOTENV",
            "PRODUCER_RESTRICT_PAGE_NETWORK",
        ] {
            cmd.env(name, "1");
        }
        for name in [
            "HYPERFRAMES_BROWSER_PATH",
            "PUPPETEER_EXECUTABLE_PATH",
            "PRODUCER_HEADLESS_SHELL_PATH",
        ] {
            cmd.env(name, &self.browser);
        }
        for prefix in ["", "HYPERFRAMES_"] {
            cmd.env(format!("{prefix}FFMPEG_PATH"), &self.ffmpeg)
                .env(format!("{prefix}FFPROBE_PATH"), &self.ffprobe);
        }
        cmd.env("HYPERFRAMES_CONFIG_DIR", home.join("config"))
            .env("HYPERFRAMES_CACHE_DIR", home.join("cache"))
            .env("PRODUCER_NON_PUBLIC_CIDRS", "0.0.0.0/0,::/0")
            .env(
                "PRODUCER_BROWSER_GPU_MODE",
                if software { "software" } else { "auto" },
            );
        Ok(cmd)
    }
}
pub fn hyperframes_render_args(out: &Path, p: &RenderParameters, software: bool) -> Vec<String> {
    let mut args = vec![
        "render".into(),
        "--output".into(),
        out.to_string_lossy().into_owned(),
        "--fps".into(),
        p.fps().to_string(),
        "--quality".into(),
        p.quality().into(),
        "--workers".into(),
    ];
    args.extend(
        if software {
            ["1", "--no-browser-gpu"]
        } else {
            ["auto", "--gpu"]
        }
        .map(String::from),
    );
    args.push("--no-best-effort".into());
    args
}
// Drain both pipes concurrently. Responses are bounded, render logs are discarded
// as they arrive. Only numeric progress leaves the process boundary.
async fn drain(
    mut stream: impl AsyncRead + Unpin,
    collect: bool,
    progress: &(dyn Fn(u8) + Sync),
) -> io::Result<Vec<u8>> {
    let mut buf = [0; 8192];
    let mut bytes = Vec::new();
    let mut num: Option<u16> = None;
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(bytes);
        }
        if collect {
            if bytes.len() + n > 8 * 1024 * 1024 {
                return Err(io::Error::other("Response too large"));
            }
            bytes.extend_from_slice(&buf[..n]);
            continue;
        }
        for &b in &buf[..n] {
            if b.is_ascii_digit() {
                num = Some((num.unwrap_or(0) * 10 + u16::from(b - b'0')).min(101));
            } else {
                if b == b'%' {
                    if let Some(p @ 0..=100) = num {
                        progress(p as u8);
                    }
                }
                num = None;
            }
        }
    }
}
async fn execute(
    cmd: &mut Command,
    collect: bool,
    progress: &(dyn Fn(u8) + Sync),
) -> Result<Vec<u8>, &'static str> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    let mut child = spawn_in_session(cmd).map_err(|_| FAILED)?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut guard = ChildGuard::new(child);
    let (status, bytes, _) = tokio::try_join!(
        guard.wait(),
        drain(stdout, collect, progress),
        drain(stderr, false, progress)
    )
    .map_err(|_| FAILED)?;
    status.success().then_some(bytes).ok_or(FAILED)
}
// Apply before the first script on the private, disposable snapshot only.
fn restrict_page(dir: &Path) -> io::Result<()> {
    const POLICY: &str = r#"<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; connect-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; media-src 'self' blob: data:; img-src 'self' data: blob:; font-src 'self' data:; frame-src 'self'; base-uri 'none'; form-action 'none'">"#;
    let path = dir.join("index.html");
    let source = std::fs::read_to_string(&path)?;
    if !source.starts_with(POLICY) {
        let text = source.trim_start_matches('\u{feff}').trim_start();
        let text = if text
            .get(..15)
            .is_some_and(|s| s.eq_ignore_ascii_case("<!doctype html>"))
        {
            &text[15..]
        } else {
            text
        };
        std::fs::remove_file(&path)?;
        std::fs::write(path, format!("{POLICY}{text}"))?;
    }
    Ok(())
}
async fn check(
    launch: &RenderLaunch,
    dir: &Path,
    scratch: &Path,
    software: bool,
) -> Result<(), &'static str> {
    restrict_page(dir).map_err(|_| INVALID)?;
    let home = tempfile::tempdir_in(scratch).map_err(|_| FAILED)?;
    let mut cmd = launch.command(dir, home.path(), software)?;
    // Piped checks otherwise spawn a detached five-minute warmCheck server
    // that outlives the job and recreates its temporary home.
    cmd.env("CI", "1").arg("check").arg(dir).arg("--json");
    if software {
        cmd.arg("--no-browser-gpu");
    }
    let bytes = tokio::time::timeout(Duration::from_secs(45), execute(&mut cmd, true, &|_| {}))
        .await
        .map_err(|_| "TIMEOUT")?
        .map_err(|_| INVALID)?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if v["ok"] == true && v["browserSkipped"] == false {
        Ok(())
    } else {
        Err(INVALID)
    }
}
pub async fn validate_candidate(
    launch: &RenderLaunch,
    dir: &Path,
    signal: CancellationToken,
) -> Result<(), String> {
    tokio::select! {biased; _=signal.cancelled()=>Err("CANCELLED".into()),result=check(launch,dir,&launch.cache_dir,false)=>result.map_err(|_|"INVALID_CANDIDATE".into())}
}
