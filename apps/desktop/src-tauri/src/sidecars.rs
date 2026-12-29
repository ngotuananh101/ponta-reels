//! Locates bundled sidecar resources and runs the AI agent entrypoint.
use crate::contracts::{
    parse_agent_result, AgentResult, AgentTask, AI_RUN_TIMEOUT_MS, AI_WIRE_BYTES,
};
use crate::db::now_ms;
use crate::error::AppError;
use crate::process::{read_bounded, spawn_in_session, ChildGuard};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const RELAY_PATH: &str = "/private/ai/messages";
const MAX_STDERR_TAIL: usize = 4 * 1024;
const SHUTDOWN_GRACE_MS: u64 = 500;

/// Returns the directory containing bundled runtime resources.
///
/// Task 19 injects the packaged resource directory from the Tauri app handle.
/// `PONTA_RESOURCES_DIR` is a development/test override only: it is ignored by
/// release builds so an untrusted environment cannot redirect sidecars.
pub fn resource_root() -> PathBuf {
    if let Some(root) = environment_test_override("PONTA_RESOURCES_DIR") {
        return root;
    }
    tauri_resource_dir()
}

pub(crate) fn environment_test_override(name: &str) -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn tauri_resource_dir() -> PathBuf {
    if cfg!(debug_assertions) {
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    }
    static INFO: std::sync::OnceLock<tauri::utils::PackageInfo> = std::sync::OnceLock::new();
    let info = INFO.get_or_init(|| tauri::utils::PackageInfo {
        name: "Ponta Studio".into(),
        version: env!("CARGO_PKG_VERSION")
            .parse()
            .unwrap_or_else(|_| "0.1.0".parse().expect("static version")),
        authors: "",
        description: "",
        crate_name: env!("CARGO_PKG_NAME"),
    });
    tauri::utils::platform::resource_dir(info, &tauri::utils::Env::default())
        .unwrap_or_default()
        .join("resources")
}

/// Returns the Node binary used to run sidecars.
pub fn node_binary() -> PathBuf {
    if let Some(path) = environment_test_override("PONTA_NODE_BIN") {
        return path;
    }
    resource_root().join("node").join(node_relative())
}

pub(crate) fn node_relative() -> &'static str {
    if cfg!(target_os = "windows") {
        "node.exe"
    } else {
        "bin/node"
    }
}

/// Validates the loopback relay endpoint shape shared by the launcher and shim.
///
/// Only `http://127.0.0.1:<port>/private/ai/messages` is accepted: no
/// userinfo, query, fragment, alternate host or alternate path.
pub fn validate_relay_url(value: &str) -> Option<u16> {
    let rest = value.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/')?;
    if path != RELAY_PATH.trim_start_matches('/') {
        return None;
    }
    if port.is_empty()
        || !port.bytes().all(|b| b.is_ascii_digit())
        || (port.len() > 1 && port.starts_with('0'))
    {
        return None;
    }
    let port = port.parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

fn valid_capability(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Launches the bundled agent entrypoint.
pub struct AgentLauncher {
    node: PathBuf,
    entry: PathBuf,
}

impl AgentLauncher {
    /// Creates a launcher for bundled resources under `root`.
    pub fn from_resources(root: &Path) -> Self {
        Self {
            node: environment_test_override("PONTA_NODE_BIN")
                .unwrap_or_else(|| root.join("node").join(node_relative())),
            entry: root.join("agent").join("entrypoint.js"),
        }
    }

    /// Runs one agent task against a fresh loopback relay capability.
    ///
    /// User cancellation maps to `ATTEMPT_LOST`; an expired task deadline or the
    /// 120 s operation cap maps to `TIMEOUT`. Invalid launch arguments return
    /// `INVALID_REQUEST`, a spawn failure `AGENT_LAUNCH_FAILED`, and a missing,
    /// oversized or malformed result `AGENT_NO_RESPONSE`. Errors never include
    /// task text, agent output or the capability.
    pub async fn run_agent(
        &self,
        task: &AgentTask,
        relay_url: &str,
        capability: &str,
        signal: CancellationToken,
    ) -> Result<AgentResult, AppError> {
        let invalid = || AppError::new("INVALID_REQUEST", "Invalid agent launch request");
        if validate_relay_url(relay_url).is_none() || !valid_capability(capability) {
            return Err(invalid());
        }
        let payload = serde_json::to_vec(task).map_err(|_| invalid())?;
        if payload.len() > AI_WIRE_BYTES {
            return Err(invalid());
        }
        let deadline_ms = task_deadline(task).ok_or_else(invalid)?;
        let remaining = deadline_ms
            .checked_sub(now_ms())
            .ok_or_else(|| AppError::new("TIMEOUT", "Agent attempt timed out"))?;
        if signal.is_cancelled() {
            return Ok(AgentResult::Failure {
                code: "ATTEMPT_LOST".into(),
            });
        }
        if remaining <= 0 {
            return Ok(AgentResult::Failure {
                code: "TIMEOUT".into(),
            });
        }
        let cap = remaining.min(AI_RUN_TIMEOUT_MS);
        let duration =
            Duration::from_millis(u64::try_from(cap).unwrap_or(AI_RUN_TIMEOUT_MS as u64));
        let deadline = Instant::now() + duration;

        let work = tempfile::Builder::new()
            .prefix("studio-agent-")
            .tempdir()
            .map_err(|_| {
                AppError::new("AGENT_LAUNCH_FAILED", "Could not prepare agent workspace")
            })?;
        let dir = work.path().to_path_buf();
        #[cfg(unix)]
        restrict_directory(&dir).map_err(|_| {
            AppError::new("AGENT_LAUNCH_FAILED", "Could not prepare agent workspace")
        })?;
        let mut command = tokio::process::Command::new(&self.node);
        command
            .arg(&self.entry)
            .current_dir(&dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_env(&mut command, &dir, relay_url, capability);
        let child = spawn_in_session(&mut command)
            .map_err(|_| AppError::new("AGENT_LAUNCH_FAILED", "Could not launch agent sidecar"))?;
        let mut guard = ChildGuard::new(child);
        let pipes = guard.child_mut().and_then(|child| {
            Some((
                child.stdin.take()?,
                child.stdout.take()?,
                child.stderr.take()?,
            ))
        });
        let Some((mut stdin, stdout, stderr)) = pipes else {
            return Err(AppError::new(
                "AGENT_LAUNCH_FAILED",
                "Could not open agent pipes",
            ));
        };
        let mut stderr_task = tokio::spawn(async move {
            let mut tail = StderrTail::default();
            let mut chunk = [0u8; 8192];
            let mut stderr = stderr;
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => tail.push(&chunk[..n]),
                }
            }
            tail
        });
        let mut writer_task = tokio::spawn(async move {
            let _ = stdin.write_all(&payload).await;
            let _ = stdin.shutdown().await;
        });
        let mut stdout_future = std::pin::pin!(read_bounded(stdout, AI_WIRE_BYTES));
        let outcome = collect(&mut guard, &mut stdout_future, deadline, &signal).await;
        match outcome {
            Collected::Result(result) => {
                guard.kill_tree();
                cleanup(&mut guard, &mut writer_task, &mut stderr_task).await;
                Ok(result)
            }
            Collected::Cancelled => {
                guard.kill_tree();
                cleanup(&mut guard, &mut writer_task, &mut stderr_task).await;
                Ok(AgentResult::Failure {
                    code: "ATTEMPT_LOST".into(),
                })
            }
            Collected::TimedOut => {
                guard.kill_tree();
                cleanup(&mut guard, &mut writer_task, &mut stderr_task).await;
                Ok(AgentResult::Failure {
                    code: "TIMEOUT".into(),
                })
            }
            Collected::Invalid => {
                guard.kill_tree();
                cleanup(&mut guard, &mut writer_task, &mut stderr_task).await;
                Err(AppError::new(
                    "AGENT_NO_RESPONSE",
                    "Agent returned no valid result",
                ))
            }
        }
    }
}

enum Collected {
    Result(AgentResult),
    Cancelled,
    TimedOut,
    Invalid,
}

/// Collects the single stdout result while the child runs.
///
/// The stdin writer and stderr ring run as tasks, so a child that stops reading
/// stdin or writes heavily to stderr cannot stall result collection. When the
/// direct child exits, its process group is killed so descendants cannot keep
/// inherited stdout handles open; trailing output is then drained within the
/// remaining deadline.
async fn collect<F>(
    guard: &mut ChildGuard,
    stdout: &mut std::pin::Pin<&mut F>,
    deadline: Instant,
    signal: &CancellationToken,
) -> Collected
where
    F: std::future::Future<Output = std::io::Result<Vec<u8>>> + ?Sized,
{
    tokio::select! {
        biased;
        _ = signal.cancelled() => Collected::Cancelled,
        _ = tokio::time::sleep_until(deadline) => Collected::TimedOut,
        _result = guard.wait() => {
            guard.kill_tree();
            // Drain output the child wrote before exiting; descendants are gone.
            tokio::select! {
                biased;
                _ = signal.cancelled() => Collected::Cancelled,
                _ = tokio::time::sleep_until(deadline) => Collected::TimedOut,
                read = stdout.as_mut() => match read {
                    Ok(bytes) => classify(&bytes),
                    Err(_) => Collected::Invalid,
                },
            }
        }
        read = stdout.as_mut() => match read {
            Ok(bytes) => classify(&bytes),
            Err(_) => Collected::Invalid,
        },
    }
}

fn classify(bytes: &[u8]) -> Collected {
    match parse_agent_result(bytes) {
        Ok(result) => Collected::Result(result),
        Err(()) => Collected::Invalid,
    }
}

async fn cleanup(
    guard: &mut ChildGuard,
    writer: &mut tokio::task::JoinHandle<()>,
    stderr: &mut tokio::task::JoinHandle<StderrTail>,
) {
    let grace = Duration::from_millis(SHUTDOWN_GRACE_MS);
    let _ = tokio::time::timeout(grace, guard.wait()).await;
    let _ = tokio::time::timeout(grace, writer).await;
    let _ = tokio::time::timeout(grace, stderr).await;
}

fn task_deadline(task: &AgentTask) -> Option<i64> {
    match task {
        AgentTask::Probe { deadline_ms, .. } | AgentTask::Edit { deadline_ms, .. } => {
            Some(*deadline_ms)
        }
    }
}

fn configure_env(
    command: &mut tokio::process::Command,
    dir: &Path,
    relay_url: &str,
    capability: &str,
) {
    let dir = dir.as_os_str();
    command.env("PATH", platform_path());
    command.env("HOME", dir);
    command.env("TMPDIR", dir);
    #[cfg(windows)]
    {
        command.env("TEMP", dir);
        command.env("TMP", dir);
        command.env("USERPROFILE", dir);
        command.env("LOCALAPPDATA", dir);
    }
    command.env("PONTA_RELAY_URL", relay_url);
    command.env("PONTA_RELAY_CAPABILITY", capability);
    command.env("NO_COLOR", "1");
    command.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
}

fn platform_path() -> OsString {
    if cfg!(windows) {
        OsString::from("C:\\Windows\\System32;C:\\Windows")
    } else {
        OsString::from("/usr/local/bin:/usr/bin:/bin")
    }
}

#[cfg(unix)]
fn restrict_directory(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Serializes tests that mutate process-wide environment variables.
#[cfg(test)]
static ENV_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct StderrTail {
    bytes: Vec<u8>,
}

impl StderrTail {
    fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() >= MAX_STDERR_TAIL {
            self.bytes.clear();
            self.bytes
                .extend_from_slice(&data[data.len() - MAX_STDERR_TAIL..]);
            return;
        }
        self.bytes.extend_from_slice(data);
        if self.bytes.len() > MAX_STDERR_TAIL {
            let overflow = self.bytes.len() - MAX_STDERR_TAIL;
            self.bytes.drain(..overflow);
        }
    }

    #[cfg(test)]
    fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    fn token() -> CancellationToken {
        CancellationToken::new()
    }

    fn host_node() -> PathBuf {
        static NODE: OnceLock<PathBuf> = OnceLock::new();
        NODE.get_or_init(|| {
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
                .map(|dir| dir.join("node"))
                .find(|path| path.is_file())
                .unwrap_or_else(|| PathBuf::from("node"))
        })
        .clone()
    }

    fn scripted(script: &str) -> (tempfile::TempDir, AgentLauncher) {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("entry.js");
        std::fs::write(&entry, script).unwrap();
        (
            dir,
            AgentLauncher {
                node: host_node(),
                entry,
            },
        )
    }

    fn task() -> AgentTask {
        AgentTask::Probe {
            model: "claude-test".into(),
            deadline_ms: crate::db::now_ms() + 5_000,
        }
    }

    fn expect_err(result: Result<AgentResult, AppError>) -> AppError {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error,
        }
    }

    fn expect_failure(result: AgentResult, code: &str) {
        match result {
            AgentResult::Failure { code: actual } => assert_eq!(actual, code),
            AgentResult::Success { .. } => panic!("expected failure {code}"),
        }
    }

    #[cfg(unix)]
    fn process_alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    async fn wait_dead(pid: i32) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if !process_alive(pid) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    async fn wait_pid_file(path: &Path) -> i32 {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<i32>() {
                    return pid;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pid file was not written"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn resource_root_and_node_binary_resolve_expected_paths() {
        let _env = ENV_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("PONTA_RESOURCES_DIR", dir.path());
        std::env::set_var("PONTA_NODE_BIN", dir.path().join("custom-node"));
        assert_eq!(resource_root(), dir.path());
        assert_eq!(node_binary(), dir.path().join("custom-node"));
        assert_eq!(
            AgentLauncher::from_resources(dir.path()).node,
            dir.path().join("custom-node")
        );
        std::env::remove_var("PONTA_NODE_BIN");
        let expected = if cfg!(windows) {
            "node/node.exe"
        } else {
            "node/bin/node"
        };
        assert_eq!(node_binary(), dir.path().join(expected));
        let launcher = AgentLauncher::from_resources(dir.path());
        assert_eq!(launcher.node, dir.path().join(expected));
        assert_eq!(launcher.entry, dir.path().join("agent/entrypoint.js"));
        std::env::remove_var("PONTA_RESOURCES_DIR");
    }

    #[test]
    fn run_agent_future_is_send() {
        fn assert_send<F: std::future::Future + Send>(_: F) {}
        let (_dir, launcher) = scripted("process.exit(0)");
        let task = task();
        let relay = "http://127.0.0.1:1234/private/ai/messages";
        let capability = "A".repeat(43);
        assert_send(launcher.run_agent(&task, relay, &capability, token()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn run_agent_future_runs_under_tokio_spawn() {
        let (_dir, launcher) = scripted(
            "process.stdin.resume(); process.stdin.on('end',()=>process.stdout.write('{\"ok\":false,\"code\":\"AGENT_FAILED\"}'));",
        );
        let task = task();
        let relay = "http://127.0.0.1:1234/private/ai/messages";
        let capability = "A".repeat(43);
        let result = tokio::spawn(async move {
            launcher
                .run_agent(&task, relay, &capability, token())
                .await
                .unwrap()
        })
        .await
        .unwrap();
        expect_failure(result, "AGENT_FAILED");
    }

    #[tokio::test]
    async fn rejects_invalid_arguments_before_spawning() {
        let (_dir, launcher) = scripted("process.exit(1)");
        for relay in [
            "http://127.0.0.1:1234/private/ai/messages?x=1",
            "http://user@127.0.0.1:1234/private/ai/messages",
            "http://localhost:1234/private/ai/messages",
            "https://127.0.0.1:1234/private/ai/messages",
            "http://127.0.0.1/private/ai/messages",
            "http://127.0.0.1:0/private/ai/messages",
            "http://127.0.0.1:65536/private/ai/messages",
            "http://127.0.0.1:1234/private/ai/messages/",
            "http://127.0.0.1:01234/private/ai/messages",
            "http://127.0.0.1:1234/private/ai/messages#frag",
            "http://127.0.0.1:+1234/private/ai/messages",
            "http://127.0.0.1:1234/private/ai/other",
        ] {
            let error = expect_err(
                launcher
                    .run_agent(&task(), relay, &"A".repeat(43), token())
                    .await,
            );
            assert_eq!(error.code, "INVALID_REQUEST", "{relay}");
        }
        for capability in [
            String::new(),
            "short".into(),
            "A".repeat(42),
            "A".repeat(44),
            format!("{}=", "A".repeat(42)),
            format!("{}+", "A".repeat(42)),
            format!("{} ", "A".repeat(42)),
            format!("é{}", "A".repeat(42)),
        ] {
            let error = expect_err(
                launcher
                    .run_agent(
                        &task(),
                        "http://127.0.0.1:1234/private/ai/messages",
                        &capability,
                        token(),
                    )
                    .await,
            );
            assert_eq!(error.code, "INVALID_REQUEST");
        }
        assert!(validate_relay_url("http://127.0.0.1:1/private/ai/messages").is_some());
        assert!(validate_relay_url("http://127.0.0.1:65535/private/ai/messages").is_some());
        assert!(validate_relay_url("http://127.0.0.1:65536/private/ai/messages").is_none());
    }

    #[tokio::test]
    async fn cancelled_before_start_maps_to_attempt_lost() {
        let (_dir, launcher) = scripted("process.exit(1)");
        let signal = token();
        signal.cancel();
        expect_failure(
            launcher
                .run_agent(
                    &task(),
                    "http://127.0.0.1:1234/private/ai/messages",
                    &"A".repeat(43),
                    signal,
                )
                .await
                .unwrap(),
            "ATTEMPT_LOST",
        );
    }

    #[tokio::test]
    async fn expired_task_deadline_maps_to_timeout() {
        let (_dir, launcher) = scripted("process.exit(1)");
        let mut task = task();
        if let AgentTask::Probe { deadline_ms, .. } = &mut task {
            *deadline_ms = crate::db::now_ms();
        }
        expect_failure(
            launcher
                .run_agent(
                    &task,
                    "http://127.0.0.1:1234/private/ai/messages",
                    &"A".repeat(43),
                    token(),
                )
                .await
                .unwrap(),
            "TIMEOUT",
        );
    }

    #[tokio::test]
    async fn spawns_with_restricted_env_fresh_cwd_and_passes_stdin() {
        let _env = ENV_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("report.json");
        let script = format!(
            "const fs=require('node:fs'); let s=''; process.stdin.on('data',c=>s+=c); process.stdin.on('end',()=>{{\
             fs.writeFileSync({:?}, JSON.stringify({{env:process.env,cwd:process.cwd(),mode:fs.statSync(process.cwd()).mode&0o777,stdin:s}}));\
             process.stdout.write(JSON.stringify({{ok:false,code:'AGENT_FAILED'}}));}});",
            report.to_string_lossy()
        );
        let (_script_dir, launcher) = scripted(&script);
        std::env::set_var("PONTA_TEST_SECRET", "do-not-leak");
        let task = AgentTask::Edit {
            model: "claude-test".into(),
            deadline_ms: crate::db::now_ms() + 5_000,
            prompt: "secret prompt".into(),
            sources: Default::default(),
        };
        let result = launcher
            .run_agent(
                &task,
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                token(),
            )
            .await
            .unwrap();
        std::env::remove_var("PONTA_TEST_SECRET");
        expect_failure(result, "AGENT_FAILED");
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        let env = report["env"].as_object().unwrap();
        assert!(!env.contains_key("PONTA_TEST_SECRET"));
        assert!(!env.contains_key("PONTA_NODE_BIN"));
        assert!(!env.contains_key("PONTA_TEST_SECRET_2"));
        let mut keys: Vec<&String> = env.keys().collect();
        keys.sort();
        let mut expected = vec![
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "HOME",
            "NO_COLOR",
            "PATH",
            "PONTA_RELAY_CAPABILITY",
            "PONTA_RELAY_URL",
            "TMPDIR",
        ];
        #[cfg(windows)]
        expected.extend(["TEMP", "TMP", "USERPROFILE", "LOCALAPPDATA"]);
        expected.sort();
        assert_eq!(keys, expected);
        assert_eq!(
            env["PONTA_RELAY_URL"],
            "http://127.0.0.1:1234/private/ai/messages"
        );
        assert_eq!(env["PONTA_RELAY_CAPABILITY"], "A".repeat(43));
        assert_eq!(env["NO_COLOR"], "1");
        assert_eq!(env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
        assert_eq!(env["PATH"].as_str(), platform_path().to_str());
        let cwd = report["cwd"].as_str().unwrap();
        let home = env["HOME"].as_str().unwrap();
        let tmp = env["TMPDIR"].as_str().unwrap();
        assert_eq!(cwd, home);
        assert_eq!(cwd, tmp);
        assert_ne!(cwd, dir.path().to_string_lossy());
        assert!(
            !std::path::Path::new(cwd).exists(),
            "temp cwd not cleaned up"
        );
        #[cfg(unix)]
        assert_eq!(report["mode"].as_u64(), Some(0o700));
        assert_eq!(
            report["stdin"].as_str().unwrap(),
            serde_json::to_string(&task).unwrap()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_child_and_grandchild_and_maps_to_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let child_pid = dir.path().join("child.pid");
        let grandchild_pid = dir.path().join("grandchild.pid");
        let script = format!(
            "const {{ spawn }} = require('node:child_process');\
             const fs = require('node:fs');\
             const grandchild = spawn(process.execPath, ['-e', 'setInterval(() => {{}}, 1000)'], {{ stdio: 'ignore' }});\
             fs.writeFileSync({:?}, String(process.pid));\
             fs.writeFileSync({:?}, String(grandchild.pid));\
             setInterval(() => {{}}, 1000);",
            child_pid.to_string_lossy(),
            grandchild_pid.to_string_lossy()
        );
        let (_script_dir, launcher) = scripted(&script);
        let mut task = task();
        if let AgentTask::Probe { deadline_ms, .. } = &mut task {
            *deadline_ms = crate::db::now_ms() + 500;
        }
        let started = tokio::time::Instant::now();
        let result = launcher
            .run_agent(
                &task,
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                token(),
            )
            .await
            .unwrap();
        expect_failure(result, "TIMEOUT");
        assert!(started.elapsed() < Duration::from_secs(4));
        let child = wait_pid_file(&child_pid).await;
        let grandchild = wait_pid_file(&grandchild_pid).await;
        assert!(wait_dead(child).await, "child stayed alive");
        assert!(wait_dead(grandchild).await, "grandchild stayed alive");
    }

    #[tokio::test]
    async fn parses_valid_result_and_bounds_stdout() {
        let (_dir, launcher) = scripted(
            "process.stdin.resume(); process.stdin.on('end',()=>process.stdout.write('{\"ok\":true,\"usage\":null}'));",
        );
        let result = launcher
            .run_agent(
                &task(),
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                token(),
            )
            .await
            .unwrap();
        assert!(matches!(
            result,
            AgentResult::Success {
                delta: None,
                usage: None
            }
        ));
        let (_dir, launcher) = scripted(&format!(
            "process.stdout.write('{{\"ok\":true,\"usage\":null}}'); process.stdout.write(' '.repeat({})); setInterval(()=>{{}}, 1000);",
            AI_WIRE_BYTES
        ));
        let started = tokio::time::Instant::now();
        let error = expect_err(
            launcher
                .run_agent(
                    &task(),
                    "http://127.0.0.1:1234/private/ai/messages",
                    &"A".repeat(43),
                    token(),
                )
                .await,
        );
        assert_eq!(error.code, "AGENT_NO_RESPONSE");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[tokio::test]
    async fn invalid_or_missing_result_is_agent_no_response() {
        for script in [
            "process.stdout.write('not json')",
            "process.stdout.write('{\"ok\":false,\"code\":\"UNKNOWN\"}')",
            "process.exit(0)",
        ] {
            let (_dir, launcher) = scripted(script);
            let error = expect_err(
                launcher
                    .run_agent(
                        &task(),
                        "http://127.0.0.1:1234/private/ai/messages",
                        &"A".repeat(43),
                        token(),
                    )
                    .await,
            );
            assert_eq!(error.code, "AGENT_NO_RESPONSE");
        }
    }

    #[tokio::test]
    async fn remaining_deadline_is_capped_and_task_wire_size_is_bounded() {
        let (_dir, launcher) = scripted("setInterval(()=>{}, 1000);");
        let mut short = task();
        if let AgentTask::Probe { deadline_ms, .. } = &mut short {
            *deadline_ms = crate::db::now_ms() + 150;
        }
        let started = tokio::time::Instant::now();
        expect_failure(
            launcher
                .run_agent(
                    &short,
                    "http://127.0.0.1:1234/private/ai/messages",
                    &"A".repeat(43),
                    token(),
                )
                .await
                .unwrap(),
            "TIMEOUT",
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        let oversized = AgentTask::Edit {
            model: "claude-test".into(),
            deadline_ms: crate::db::now_ms() + 5_000,
            prompt: "x".repeat(AI_WIRE_BYTES),
            sources: Default::default(),
        };
        let error = expect_err(
            launcher
                .run_agent(
                    &oversized,
                    "http://127.0.0.1:1234/private/ai/messages",
                    &"A".repeat(43),
                    token(),
                )
                .await,
        );
        assert_eq!(error.code, "INVALID_REQUEST");
    }

    #[tokio::test]
    async fn user_cancel_maps_to_attempt_lost() {
        let (_dir, launcher) = scripted("setInterval(()=>{}, 1000);");
        let signal = token();
        let cancel = signal.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            cancel.cancel();
        });
        let started = tokio::time::Instant::now();
        let result = launcher
            .run_agent(
                &task(),
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                signal,
            )
            .await
            .unwrap();
        expect_failure(result, "ATTEMPT_LOST");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn finishes_when_child_ignores_stdin_and_writes_large_stderr() {
        let script = "process.stdin.pause(); process.stderr.write('stderr '.repeat(50000)); setTimeout(()=>process.stdout.write('{\"ok\":false,\"code\":\"AGENT_FAILED\"}'), 20);";
        let (_dir, launcher) = scripted(script);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            launcher.run_agent(
                &task(),
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                token(),
            ),
        )
        .await
        .expect("sidecar hung")
        .unwrap();
        expect_failure(result, "AGENT_FAILED");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exits_promptly_when_grandchild_holds_stdout_open() {
        let dir = tempfile::tempdir().unwrap();
        let grandchild_pid = dir.path().join("grandchild.pid");
        let script = format!(
            "const {{ spawn }} = require('node:child_process');\
             const fs = require('node:fs');\
             const grandchild = spawn(process.execPath, ['-e', 'setInterval(() => {{}}, 1000)'], {{ stdio: 'inherit' }});\
             fs.writeFileSync({:?}, String(grandchild.pid));\
             process.stdout.write(JSON.stringify({{ok:false,code:'AGENT_FAILED'}}));\
             process.exit(0);",
            grandchild_pid.to_string_lossy()
        );
        let (_script_dir, launcher) = scripted(&script);
        let started = tokio::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            launcher.run_agent(
                &task(),
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                token(),
            ),
        )
        .await
        .expect("sidecar hung on inherited stdout handle")
        .unwrap();
        expect_failure(result, "AGENT_FAILED");
        assert!(started.elapsed() < Duration::from_secs(4));
        let grandchild = wait_pid_file(&grandchild_pid).await;
        assert!(wait_dead(grandchild).await, "grandchild stayed alive");
    }

    #[tokio::test]
    async fn missing_binary_is_a_launch_failure() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("entry.js");
        std::fs::write(&entry, "").unwrap();
        let launcher = AgentLauncher {
            node: dir.path().join("missing-node"),
            entry,
        };
        let error = expect_err(
            launcher
                .run_agent(
                    &task(),
                    "http://127.0.0.1:1234/private/ai/messages",
                    &"A".repeat(43),
                    token(),
                )
                .await,
        );
        assert_eq!(error.code, "AGENT_LAUNCH_FAILED");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_the_future_kills_the_sidecar_tree() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let script = format!(
            "const fs = require('node:fs');\
             fs.writeFileSync({:?}, String(process.pid));\
             setInterval(() => {{}}, 1000);",
            pid_file.to_string_lossy()
        );
        let (_script_dir, launcher) = scripted(&script);
        let result = tokio::time::timeout(
            Duration::from_millis(300),
            launcher.run_agent(
                &task(),
                "http://127.0.0.1:1234/private/ai/messages",
                &"A".repeat(43),
                token(),
            ),
        )
        .await;
        assert!(result.is_err());
        let pid = wait_pid_file(&pid_file).await;
        assert!(wait_dead(pid).await, "sidecar stayed alive after drop");
    }

    #[tokio::test]
    async fn stderr_tail_keeps_only_the_last_bounded_bytes() {
        let mut tail = StderrTail::default();
        tail.push(b"");
        assert!(tail.as_bytes().is_empty());
        tail.push(b"abcdef");
        tail.push(b"1234");
        assert_eq!(tail.as_bytes(), b"abcdef1234");
        let overflow = vec![b'x'; MAX_STDERR_TAIL + 10];
        tail.push(&overflow);
        assert_eq!(tail.as_bytes().len(), MAX_STDERR_TAIL);
        assert!(tail.as_bytes().iter().all(|b| *b == b'x'));
        tail.push(b"tail");
        assert_eq!(tail.as_bytes().len(), MAX_STDERR_TAIL);
        assert!(tail.as_bytes().ends_with(b"tail"));
        let huge = vec![b'y'; MAX_STDERR_TAIL * 2];
        tail.push(&huge);
        assert_eq!(tail.as_bytes().len(), MAX_STDERR_TAIL);
        assert!(tail.as_bytes().iter().all(|b| *b == b'y'));
    }
}
