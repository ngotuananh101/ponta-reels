use serde::Serialize;
use std::{path::Path, time::Duration};
use sysinfo::{CpuRefreshKind, Disks, System};
use tokio::process::Command;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineInfo {
    operating_system: Option<String>,
    architecture: String,
    cpu_model: Option<String>,
    physical_cores: Option<usize>,
    logical_cores: usize,
    memory_total_bytes: u64,
    memory_available_bytes: u64,
    gpus: Vec<String>,
    storage: Option<StorageInfo>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StorageInfo {
    name: String,
    total_bytes: u64,
    available_bytes: u64,
}

impl MachineInfo {
    pub fn read(data_dir: &Path) -> Self {
        let mut system = System::new();
        system.refresh_cpu_list(CpuRefreshKind::nothing());
        system.refresh_memory();
        let disks = Disks::new_with_refreshed_list();
        let data_dir = data_dir.canonicalize().unwrap_or_else(|_| data_dir.into());
        let mount = storage_mount(&data_dir, disks.iter().map(|disk| disk.mount_point()));
        let storage = disks
            .iter()
            .find(|disk| Some(disk.mount_point()) == mount)
            .map(|disk| StorageInfo {
                name: disk.name().to_string_lossy().into_owned(),
                total_bytes: disk.total_space(),
                available_bytes: disk.available_space(),
            });
        Self {
            operating_system: System::long_os_version().or_else(System::name),
            architecture: std::env::consts::ARCH.into(),
            cpu_model: system
                .cpus()
                .first()
                .map(|cpu| cpu.brand().trim().to_string())
                .filter(|name| !name.is_empty()),
            physical_cores: System::physical_core_count(),
            logical_cores: system.cpus().len(),
            memory_total_bytes: system.total_memory(),
            memory_available_bytes: system.available_memory(),
            gpus: Vec::new(),
            storage,
        }
    }

    pub async fn with_gpus(mut self) -> Self {
        self.gpus = gpu_names().await.unwrap_or_default();
        self.gpus.retain(|name| !name.trim().is_empty());
        self.gpus.sort();
        self.gpus.dedup();
        self
    }
}

fn storage_mount<'a>(data_dir: &Path, mounts: impl Iterator<Item = &'a Path>) -> Option<&'a Path> {
    mounts
        .filter(|mount| data_dir.starts_with(mount))
        .max_by_key(|mount| mount.components().count())
}

async fn command_output(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).env("LC_ALL", "C").kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let output = tokio::time::timeout(Duration::from_secs(3), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "linux")]
async fn gpu_names() -> Option<Vec<String>> {
    let program = ["/usr/bin/lspci", "/usr/sbin/lspci", "/sbin/lspci"]
        .into_iter()
        .find(|program| Path::new(program).is_file())?;
    let output = command_output(program, &["-mm"]).await?;
    Some(parse_pci_gpus(&output))
}

#[cfg(target_os = "linux")]
fn parse_pci_gpus(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('"').collect();
            if !matches!(
                *fields.get(1)?,
                "VGA compatible controller" | "3D controller" | "Display controller"
            ) {
                return None;
            }
            Some(
                format!("{} {}", fields.get(3)?, fields.get(5)?)
                    .trim()
                    .to_owned(),
            )
        })
        .collect()
}

#[cfg(target_os = "windows")]
async fn gpu_names() -> Option<Vec<String>> {
    let program = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let output = command_output(program, &["-NoProfile", "-NonInteractive", "-Command", "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; @(Get-CimInstance Win32_VideoController | ForEach-Object { $_.Name }) | ConvertTo-Json -Compress"]).await?;
    let value: serde_json::Value =
        serde_json::from_str(output.trim_start_matches('\u{feff}')).ok()?;
    Some(match value {
        serde_json::Value::String(name) => vec![name],
        serde_json::Value::Array(names) => names
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    })
}

#[cfg(target_os = "macos")]
async fn gpu_names() -> Option<Vec<String>> {
    let output = command_output(
        "/usr/sbin/system_profiler",
        &["SPDisplaysDataType", "-json"],
    )
    .await?;
    let value: serde_json::Value = serde_json::from_str(&output).ok()?;
    Some(
        value["SPDisplaysDataType"]
            .as_array()?
            .iter()
            .filter_map(|gpu| gpu["sppci_model"].as_str().map(str::to_owned))
            .collect(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
async fn gpu_names() -> Option<Vec<String>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_matches_the_data_volume_and_respects_path_boundaries() {
        let mounts = [
            Path::new("/"),
            Path::new("/home"),
            Path::new("/home/user/data"),
        ];
        assert_eq!(
            storage_mount(Path::new("/home/user/data/studio"), mounts.into_iter()),
            Some(Path::new("/home/user/data"))
        );
        assert_eq!(
            storage_mount(Path::new("/home/user/database"), mounts.into_iter()),
            Some(Path::new("/home"))
        );
        assert_eq!(
            storage_mount(Path::new("/elsewhere"), std::iter::empty()),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gpu_list_includes_all_display_controllers_and_skips_audio() {
        let output = r#"00:02.0 "VGA compatible controller" "Intel Corporation" "UHD Graphics" -r04
01:00.0 "3D controller" "NVIDIA Corporation" "RTX 4070"
01:00.1 "Audio device" "NVIDIA Corporation" "Audio Controller"
02:00.0 "Display controller" "AMD" "Radeon Graphics"
invalid"#;
        assert_eq!(
            parse_pci_gpus(output),
            [
                "Intel Corporation UHD Graphics",
                "NVIDIA Corporation RTX 4070",
                "AMD Radeon Graphics"
            ]
        );
        assert!(parse_pci_gpus("").is_empty());
    }

    #[tokio::test]
    async fn reads_native_memory_cpu_and_data_volume_without_requiring_a_gpu() {
        let dir = tempfile::tempdir().unwrap();
        let info = MachineInfo::read(dir.path()).with_gpus().await;
        assert!(info.logical_cores > 0);
        assert!(info.memory_total_bytes > 0);
        assert!(info.memory_available_bytes <= info.memory_total_bytes);
        let storage = info.storage.unwrap();
        assert!(storage.total_bytes > 0);
        assert!(storage.available_bytes <= storage.total_bytes);
    }
}
