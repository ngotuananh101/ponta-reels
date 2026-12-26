//! Generic child-process lifecycle helpers shared by sidecar launchers.
use std::io;
use std::process::ExitStatus;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// A spawned child with a guaranteed process-tree kill on drop.
pub struct ChildGuard {
    child: Option<Child>,
    pid: Option<u32>,
    #[cfg(windows)]
    job: Option<windows_sys::Win32::Foundation::HANDLE>,
}

// The Windows job handle is an owned kernel HANDLE with no thread affinity and
// is only closed/terminated by `&mut self`, so moving the guard across threads
// is sound. This keeps launcher futures `Send` for Tauri commands.
#[cfg(windows)]
unsafe impl Send for ChildGuard {}

impl ChildGuard {
    /// Creates a guard around an already spawned child.
    pub fn new(child: Child) -> Self {
        let pid = child.id();
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut guard = Self {
            child: Some(child),
            pid,
            #[cfg(windows)]
            job: None,
        };
        #[cfg(windows)]
        if let Some(handle) = guard.process_handle() {
            guard.attach_job(handle);
        }
        guard
    }

    #[cfg(windows)]
    fn process_handle(&self) -> Option<windows_sys::Win32::Foundation::HANDLE> {
        self.child
            .as_ref()
            .and_then(Child::raw_handle)
            .map(|handle| handle as windows_sys::Win32::Foundation::HANDLE)
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Returns a mutable reference to the child for stream access.
    pub fn child_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let Some(child) = self.child.as_mut() else {
            return Err(io::Error::other("Child already collected"));
        };
        let status = child.wait().await?;
        #[cfg(windows)]
        self.close_job();
        Ok(status)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.as_mut().map_or(Ok(None), Child::try_wait)
    }

    /// Kills the whole process tree, including descendants that inherited handles.
    pub fn kill_tree(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            // The child is its own session and process-group leader via setsid().
            let _ = unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
        #[cfg(windows)]
        self.kill_windows_tree();
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_tree();
        #[cfg(windows)]
        self.close_job();
        // Tokio's Child drop reaps the direct child when kill_on_drop is set.
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}

/// Spawns a command in a new session (Unix) so kill_tree can address the group.
#[cfg(unix)]
pub fn spawn_in_session(command: &mut Command) -> io::Result<Child> {
    // The child must be terminated by the group kill even if it ignores the direct signal.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.kill_on_drop(true).spawn()
}

/// Spawns a command; process-tree kill uses a Windows Job Object or taskkill fallback.
#[cfg(windows)]
pub fn spawn_in_session(command: &mut Command) -> io::Result<Child> {
    command.kill_on_drop(true).spawn()
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_in_session(command: &mut Command) -> io::Result<Child> {
    command.kill_on_drop(true).spawn()
}

/// Reads a stream to EOF but fails once more than `max` bytes arrive.
pub async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if max == 0 {
        let mut probe = [0u8; 1];
        if reader.read(&mut probe).await? > 0 {
            return Err(io::Error::other("stream exceeds limit"));
        }
        return Ok(bytes);
    }
    let mut chunk = vec![0u8; (max + 1).min(64 * 1024)];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok(bytes);
        }
        if bytes.len().saturating_add(read) > max {
            return Err(io::Error::other("stream exceeds limit"));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
}

#[cfg(windows)]
impl ChildGuard {
    fn attach_job(&mut self, handle: windows_sys::Win32::Foundation::HANDLE) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return;
            }
            let mut info = std::mem::zeroed::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            let assigned = set != 0 && AssignProcessToJobObject(job, handle) != 0;
            if assigned {
                self.job = Some(job);
            } else {
                CloseHandle(job);
            }
        }
    }

    fn close_job(&mut self) {
        if let Some(job) = self.job.take() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(job);
            }
        }
    }

    fn kill_windows_tree(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        let had_job = if let Some(job) = self.job.take() {
            unsafe {
                TerminateJobObject(job, 1);
                CloseHandle(job);
            }
            true
        } else {
            false
        };
        if had_job {
            return;
        }
        if let Some(pid) = self.pid {
            let pid = pid.to_string();
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", pid.as_str(), "/T", "/F"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_bounded_accepts_exact_limit_and_rejects_overflow() {
        let exact = read_bounded(&[1u8, 2, 3][..], 3).await.unwrap();
        assert_eq!(exact, vec![1, 2, 3]);
        assert!(read_bounded(&[1u8, 2, 3, 4][..], 3).await.is_err());
        assert!(read_bounded(&[1u8][..], 0).await.is_err());
        assert!(read_bounded(&[][..], 0).await.unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_tree_terminates_grandchildren() {
        let marker = tempfile::NamedTempFile::new().unwrap();
        let pid_path = marker.path().to_path_buf();
        let script = format!(
            "const {{ spawn }} = require('node:child_process');\
             const fs = require('node:fs');\
             const child = spawn(process.execPath, ['-e', 'setInterval(() => {{}}, 1000)'], {{ stdio: 'ignore' }});\
             fs.writeFileSync({:?}, String(child.pid));\
             setInterval(() => {{}}, 1000);",
            pid_path.to_string_lossy()
        );
        let mut command = Command::new("node");
        command
            .args(["-e", &script])
            .stdin(std::process::Stdio::null());
        let child = spawn_in_session(&mut command).unwrap();
        let mut guard = ChildGuard::new(child);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let grandchild = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_path) {
                if !text.is_empty() {
                    break text.parse::<i32>().unwrap();
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "grandchild pid not written"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        guard.kill_tree();
        let exited = loop {
            let alive = unsafe { libc::kill(grandchild, 0) } == 0;
            if !alive {
                break true;
            }
            if tokio::time::Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        drop(guard);
        assert!(exited, "grandchild stayed alive");
    }
}
