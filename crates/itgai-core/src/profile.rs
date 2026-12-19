use crate::config::AppConfig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::process::Command;
use sysinfo::{Disks, System};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSummary {
    pub mount: String,
    pub fs_type: String,
    pub total_gb: f64,
    pub free_gb: f64,
    pub used_pct: f32,
}

pub const PROFILE_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineProfile {
    #[serde(default)]
    pub schema_version: u32,
    pub collected_at: DateTime<Utc>,
    pub hostname: String,
    pub os_name: String,
    pub os_version: String,
    pub kernel: String,
    pub arch: String,
    pub is_immutable_os: bool,
    pub immutable_notes: String,
    pub desktop_env: String,
    pub display_server: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub total_ram_gb: f64,
    pub gpus: Vec<String>,
    pub audio_stack: String,
    pub network_stack: String,
    pub package_managers: Vec<String>,
    pub disks: Vec<DiskSummary>,
}

impl MachineProfile {
    pub fn cache_path() -> std::path::PathBuf {
        AppConfig::data_dir().join("profile.json")
    }

    pub fn load_or_collect() -> Self {
        let path = Self::cache_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(profile) = serde_json::from_str::<Self>(&raw) {
                let age = Utc::now().signed_duration_since(profile.collected_at);
                if profile.schema_version == PROFILE_SCHEMA_VERSION && age.num_hours() < 12 {
                    return profile;
                }
            }
        }
        let fresh = Self::collect();
        let _ = fresh.save();
        fresh
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::cache_path();
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn collect() -> Self {
        let mut sys = System::new_all();
        sys.refresh_memory();
        sys.refresh_cpu_all();

        let hostname = System::host_name().unwrap_or_else(|| "unknown".into());
        let (os_name, os_version, is_immutable_os, immutable_notes) = detect_os_details();
        let kernel = System::kernel_version().unwrap_or_else(|| "unknown".into());
        let arch = std::env::consts::ARCH.to_string();

        let desktop_env = std::env::var("XDG_CURRENT_DESKTOP")
            .or_else(|_| std::env::var("DESKTOP_SESSION"))
            .unwrap_or_else(|_| {
                if cfg!(target_os = "windows") {
                    "Windows Shell".into()
                } else {
                    "Unknown".into()
                }
            });

        let display_server = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| {
            if cfg!(target_os = "windows") {
                "Win32/DWM".into()
            } else if std::env::var("WAYLAND_DISPLAY").is_ok() {
                "wayland".into()
            } else if std::env::var("DISPLAY").is_ok() {
                "x11".into()
            } else {
                "headless".into()
            }
        });

        let cpu_brand = sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown CPU".into());
        let cpu_cores = sys.cpus().len();
        let total_ram_gb = (sys.total_memory() as f64) / (1024.0 * 1024.0 * 1024.0);

        let gpus = detect_gpus();
        let audio_stack = detect_audio_stack();
        let network_stack = detect_network_stack();
        let package_managers = detect_package_managers();
        let disks = collect_disks();

        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            collected_at: Utc::now(),
            hostname,
            os_name,
            os_version,
            kernel,
            arch,
            is_immutable_os,
            immutable_notes,
            desktop_env,
            display_server,
            cpu_brand,
            cpu_cores,
            total_ram_gb,
            gpus,
            audio_stack,
            network_stack,
            package_managers,
            disks,
        }
    }

    /// Compact, structured system context block designed for prompt caching.
    pub fn to_prompt_context(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "- Device: {} ({})\n- OS: {} {} (kernel {})\n",
            self.hostname, self.arch, self.os_name, self.os_version, self.kernel
        ));
        if self.is_immutable_os {
            out.push_str(&format!(
                "- IMPORTANT IMMUTABLE OS RULE: {}\n",
                self.immutable_notes
            ));
        }
        out.push_str(&format!(
            "- Desktop/Display: {} ({})\n- CPU: {} ({} logical cores)\n- RAM: {:.1} GB\n",
            self.desktop_env, self.display_server, self.cpu_brand, self.cpu_cores, self.total_ram_gb
        ));
        if !self.gpus.is_empty() {
            out.push_str(&format!("- GPU: {}\n", self.gpus.join("; ")));
        }
        out.push_str(&format!(
            "- Audio Stack: {}\n- Network Stack: {}\n- Installed Tools/Package Managers: {}\n",
            self.audio_stack,
            self.network_stack,
            if self.package_managers.is_empty() {
                "none detected".into()
            } else {
                self.package_managers.join(", ")
            }
        ));
        if !self.disks.is_empty() {
            out.push_str("- Disks:\n");
            for d in &self.disks {
                out.push_str(&format!(
                    "  * {} ({}): {:.1} GB free / {:.1} GB total ({:.0}% used)\n",
                    d.mount, d.fs_type, d.free_gb, d.total_gb, d.used_pct
                ));
            }
        }
        out
    }
}

fn collect_disks() -> Vec<DiskSummary> {
    let disks = Disks::new_with_refreshed_list();
    let mut seen_mounts = std::collections::HashSet::new();
    let mut seen_btrfs_sizes = std::collections::HashSet::new();
    let mut result = Vec::new();
    for d in &disks {
        let total = d.total_space();
        if total < 2 * 1024 * 1024 * 1024 {
            continue; // skip tiny virtual/boot mounts < 2 GB
        }
        let mount = d.mount_point().to_string_lossy().to_string();
        if mount.starts_with("/sysroot")
            || mount.starts_with("/var/roothome")
            || mount.starts_with("/boot")
            || mount == "/etc"
            || mount == "/var"
        {
            continue;
        }
        let fs_type = d.file_system().to_string_lossy().to_string();
        if fs_type == "btrfs" && !seen_btrfs_sizes.insert(total) {
            continue; // avoid duplicate Bluefin/Silverblue btrfs subvolume entries
        }
        if !seen_mounts.insert(mount.clone()) {
            continue;
        }
        let free = d.available_space();
        let total_gb = (total as f64) / (1024.0 * 1024.0 * 1024.0);
        let free_gb = (free as f64) / (1024.0 * 1024.0 * 1024.0);
        let used_pct = if total > 0 {
            (((total - free) as f64 / total as f64) * 100.0) as f32
        } else {
            0.0
        };
        result.push(DiskSummary {
            mount,
            fs_type,
            total_gb,
            free_gb,
            used_pct,
        });
    }
    result
}

fn detect_os_details() -> (String, String, bool, String) {
    #[cfg(target_os = "linux")]
    {
        let mut name = System::name().unwrap_or_else(|| "Linux".into());
        let mut version = System::os_version().unwrap_or_default();
        let mut id = String::new();
        if let Ok(content) = fs::read_to_string("/etc/os-release") {
            for line in content.lines() {
                if let Some(val) = line.strip_prefix("NAME=") {
                    name = val.trim_matches('"').to_string();
                } else if let Some(val) = line.strip_prefix("VERSION=") {
                    version = val.trim_matches('"').to_string();
                } else if let Some(val) = line.strip_prefix("ID=") {
                    id = val.trim_matches('"').to_lowercase();
                }
            }
        }
        let ostree = Path::new("/run/ostree-booted").exists();
        let immutable_id = matches!(
            id.as_str(),
            "bluefin" | "silverblue" | "kinoite" | "bazzite" | "aurora" | "nixos" | "steamos"
        );
        let is_immutable = ostree || immutable_id;
        let notes = if is_immutable {
            format!(
                "{} is an immutable image-based Linux OS (/usr is read-only). NEVER suggest `sudo dnf install` or `apt install`. Prefer Flatpak for GUI apps, Homebrew (`brew`) for CLI tools, Distrobox for dev containers, or `ujust` / `rpm-ostree` only as a last resort.",
                name
            )
        } else {
            String::new()
        };
        (name, version, is_immutable, notes)
    }
    #[cfg(target_os = "windows")]
    {
        let name = System::long_os_version().unwrap_or_else(|| "Windows".into());
        let version = System::os_version().unwrap_or_default();
        (name, version, false, String::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let name = System::long_os_version().unwrap_or_else(|| std::env::consts::OS.into());
        let version = System::os_version().unwrap_or_default();
        (name, version, false, String::new())
    }
}

fn run_quick(cmd: &str, args: &[&str]) -> Option<String> {
    Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn command_exists(cmd: &str) -> bool {
    #[cfg(target_os = "windows")]
    let check = Command::new("where").arg(cmd).output();
    #[cfg(not(target_os = "windows"))]
    let check = Command::new("which").arg(cmd).output();
    check.map(|o| o.status.success()).unwrap_or(false)
}

fn detect_gpus() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        if let Some(out) = run_quick("lspci", &[]) {
            let gpus: Vec<String> = out
                .lines()
                .filter(|l| {
                    l.contains("VGA compatible controller")
                        || l.contains("3D controller")
                        || l.contains("Display controller")
                })
                .map(|l| {
                    l.split_once(": ")
                        .map(|(_, r)| r.trim().to_string())
                        .unwrap_or_else(|| l.trim().to_string())
                })
                .collect();
            if !gpus.is_empty() {
                return gpus;
            }
        }
        Vec::new()
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(out) = run_quick(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_VideoController).Name",
            ],
        ) {
            return out
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        Vec::new()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}

fn detect_audio_stack() -> String {
    #[cfg(target_os = "linux")]
    {
        if command_exists("wpctl") {
            "PipeWire + WirePlumber".into()
        } else if command_exists("pactl") {
            if let Some(info) = run_quick("pactl", &["info"]) {
                if info.to_lowercase().contains("pipewire") {
                    return "PipeWire (PulseAudio compat)".into();
                }
            }
            "PulseAudio".into()
        } else {
            "ALSA / Unknown".into()
        }
    }
    #[cfg(target_os = "windows")]
    {
        "Windows Audio (WASAPI)".into()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        "System Audio".into()
    }
}

fn detect_network_stack() -> String {
    #[cfg(target_os = "linux")]
    {
        let mut parts = Vec::new();
        if command_exists("nmcli") {
            parts.push("NetworkManager");
        }
        if command_exists("tailscale") {
            parts.push("Tailscale");
        }
        if command_exists("wg") {
            parts.push("WireGuard");
        }
        if parts.is_empty() {
            "Standard Linux Networking".into()
        } else {
            parts.join(" + ")
        }
    }
    #[cfg(target_os = "windows")]
    {
        "Windows Networking".into()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        "System Networking".into()
    }
}

fn detect_package_managers() -> Vec<String> {
    let candidates: &[&str] = if cfg!(target_os = "windows") {
        &["winget", "choco", "scoop", "python", "node", "git", "docker"]
    } else {
        &[
            "flatpak",
            "brew",
            "distrobox",
            "rpm-ostree",
            "ujust",
            "podman",
            "docker",
            "dnf",
            "apt",
            "pacman",
            "nix",
            "python3",
            "node",
            "git",
        ]
    };
    candidates
        .iter()
        .filter(|c| command_exists(c))
        .map(|s| (*s).to_string())
        .collect()
}
