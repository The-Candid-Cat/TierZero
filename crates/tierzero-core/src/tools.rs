use crate::config::dirs_home;
use anyhow::Result;
use chrono::{DateTime, Local};
use ignore::WalkBuilder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};
use sysinfo::{Disks, System};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthPulse {
    pub cpu_pct: f32,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_pct: f32,
    pub gpu_short: String,
    pub gpu_summary: String,
    pub disk_free_gb: f64,
    pub disk_used_pct: f32,
    pub top_ram_process: String,
    pub recent_error_count: usize,
    /// "healthy" | "warn" | "alert"
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMatch {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub modified: String,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposedAction {
    pub id: String,
    pub title: String,
    pub explanation: String,
    /// Stark plain-English description of what happens the moment this runs
    pub consequence_plain: String,
    pub command: String,
    /// "trivial_reversible" | "reversible" | "irreversible"
    pub reversibility: String,
    /// "trivial" | "moderate" | "severe" | "catastrophic"
    pub severity: String,
    pub needs_admin: bool,
    /// Exact command to undo this change (empty if irreversible)
    pub undo_command: String,
    /// Plain-English explanation of how to undo
    pub undo_hint: String,
    /// Optional ID of an earlier TierZero logged action that this builds on
    pub depends_on_action_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionExecutionResult {
    pub success: bool,
    pub exit_code: i32,
    pub output: String,
}

// --- Read-Only Safety Guardrail for Direct Terminal Execution ---

static WRITE_REDIRECT_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Matches shell redirection to files, ignoring safe `2>/dev/null` and `2>&1`
    Regex::new(r"(?:^|[^0-9])(?:>>|>\|?|&>|1>)").unwrap()
});

static DANGEROUS_TOKENS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[;&|`(\s])(rm|rmdir|mv|cp|dd|mkfs|mkfs\.\w+|fdisk|parted|shred|truncate|wipefs|chmod|chown|chgrp|kill|pkill|killall|sudo|pkexec|su|doas|reboot|shutdown|poweroff|halt|init|tee|touch|mkdir|ln|unlink|install|mount|umount|useradd|userdel|usermod|passwd|crontab|iptables|nft|ufw|del|erase|rd|format|diskpart|reg\s+(?:add|delete|import)|set-item|remove-item|new-item|clear-content|set-content|add-content|out-file|stop-process|stop-service|restart-service|start-service|stop-computer|restart-computer|python|python3|node|perl|ruby|php|lua|bash|sh|zsh|dash|fish|pwsh|powershell|cmd|eval|exec|xargs|curl|wget|nc|ncat|socat|ssh|scp|rsync)(?:$|[;&|)\s])",
    )
    .unwrap()
});

static MUTATING_SUBCMDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:systemctl\s+(?:--user\s+)?(?:start|stop|restart|reload|enable|disable|mask|unmask|daemon-reload|isolate)|(?:dnf|apt|apt-get|pacman|zypper|brew|flatpak|rpm-ostree|pip|pip3|npm|cargo|winget|choco|scoop|mas)\s+(?:install|remove|uninstall|erase|upgrade|update|purge|autoremove|override|reset|rollback|rebase|reinstall)|git\s+(?:commit|push|pull|reset|clean|checkout|switch|merge|rebase|rm|mv|stash\s+drop)|sed\s+-i|perl\s+-i|nmcli\s+(?:con|connection|dev|device|radio)\s+(?:up|down|add|delete|modify|disconnect|connect|wifi\s+connect|on|off)|wpctl\s+set-|pactl\s+set-|gsettings\s+set|dconf\s+write|fwupdmgr\s+update|ujust\s+|launchctl\s+(?:load|unload|bootout|bootstrap|kickstart|enable|disable|kill|remove)|defaults\s+(?:write|delete)|networksetup\s+-set|pmset\s+-(?:a|b|c|u)|diskutil\s+(?:erase|partition|apfs\s+delete|unmount|eject)|scutil\s+--set|osascript\s+|tar\s+.*-[a-z]*x|unzip\s+)\b|-(?:exec|execdir|ok|okdir|delete|fprint|fprintf|fls)\b|\$\(|`|system\s*\()",
    )
    .unwrap()
});

/// Verifies whether a terminal command is safe to auto-run as strictly read-only.
/// Returns `Ok(())` if read-only, or `Err(reason)` if it could modify system state.
pub fn validate_readonly_command(command: &str) -> std::result::Result<(), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("Empty command.".into());
    }

    // Strip benign `2>/dev/null` and `2>&1` before checking for file redirections
    let stripped = trimmed
        .replace("2>/dev/null", "")
        .replace("2> /dev/null", "")
        .replace("2>&1", "");

    if WRITE_REDIRECT_RE.is_match(&stripped) {
        return Err(
            "Command writes to a file via shell redirection ('>' / '>>'). Use propose_action instead."
                .into(),
        );
    }

    if let Some(m) = DANGEROUS_TOKENS_RE.find(&stripped) {
        return Err(format!(
            "Command contains state-changing or privileged operation ('{}'). Read-only terminal runner only allows inspection commands; use propose_action instead.",
            m.as_str().trim()
        ));
    }

    if let Some(m) = MUTATING_SUBCMDS_RE.find(&stripped) {
        return Err(format!(
            "Command mutates system state ('{}'). Use propose_action instead so it is properly tracked and undoable.",
            m.as_str().trim()
        ));
    }

    Ok(())
}

/// Runs any validated read-only command directly in the system terminal with a 15s timeout.
pub fn run_readonly_terminal_command(
    command: &str,
) -> std::result::Result<ActionExecutionResult, String> {
    validate_readonly_command(command)?;
    Ok(execute_shell_command(command, false, 15))
}

/// Executes a shell command (Linux `sh -c` / `pkexec`, Windows PowerShell) with timeout.
pub fn execute_shell_command(
    command: &str,
    needs_admin: bool,
    timeout_secs: u64,
) -> ActionExecutionResult {
    #[cfg(target_os = "linux")]
    let mut child = if needs_admin {
        Command::new("pkexec")
            .args(["sh", "-c", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    } else {
        Command::new("sh")
            .args(["-c", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };

    #[cfg(target_os = "windows")]
    let mut child = if needs_admin {
        // Trigger real Windows UAC elevation via Start-Process -Verb RunAs using Rust-encoded
        // UTF-16LE Base64 (`-EncodedCommand`) so quotes, `$`, pipes, and spaces NEVER break parsing.
        let out_file = std::env::temp_dir().join(format!(
            "tierzero-uac-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        ));
        let out_escaped = out_file.to_string_lossy().replace('\'', "''");
        let inner_ps = format!(
            "& {{\n{}\n}} *>&1 | Out-File -LiteralPath '{}' -Encoding utf8",
            command, out_escaped
        );
        let encoded = encode_powershell_utf16le_base64(&inner_ps);
        let launcher_ps = format!(
            "$p = Start-Process powershell -Verb RunAs -PassThru -Wait -ArgumentList @('-NoProfile','-EncodedCommand','{}'); \
             if (Test-Path -LiteralPath '{}') {{ Get-Content -LiteralPath '{}' -Raw; Remove-Item -LiteralPath '{}' -Force }}; \
             exit $p.ExitCode",
            encoded, out_escaped, out_escaped, out_escaped
        );
        Command::new("powershell")
            .args(["-NoProfile", "-Command", &launcher_ps])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    } else {
        Command::new("powershell")
            .args(["-NoProfile", "-Command", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };

    #[cfg(target_os = "macos")]
    let mut child = if needs_admin {
        let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("do shell script \"{}\" with administrator privileges", escaped);
        Command::new("osascript")
            .args(["-e", &script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    } else {
        Command::new("sh")
            .args(["-c", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    let mut child = {
        let _ = needs_admin;
        Command::new("sh")
            .args(["-c", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };

    match child {
        Err(e) => ActionExecutionResult {
            success: false,
            exit_code: -1,
            output: format!("Failed to start command: {}", e),
        },
        Ok(ref mut c) => {
            let start = Instant::now();
            let timeout = Duration::from_secs(timeout_secs);
            loop {
                match c.try_wait() {
                    Ok(Some(status)) => {
                        let mut stdout = String::new();
                        let mut stderr = String::new();
                        if let Some(mut s) = c.stdout.take() {
                            use std::io::Read;
                            let _ = s.read_to_string(&mut stdout);
                        }
                        if let Some(mut s) = c.stderr.take() {
                            use std::io::Read;
                            let _ = s.read_to_string(&mut stderr);
                        }
                        let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
                            (false, true) => stdout,
                            (true, false) => stderr,
                            (false, false) => {
                                format!("{}\n[stderr]\n{}", stdout.trim(), stderr.trim())
                            }
                            (true, true) => "(command completed with no output)".into(),
                        };
                        return ActionExecutionResult {
                            success: status.success(),
                            exit_code: status.code().unwrap_or(-1),
                            output: truncate(&combined, 5000),
                        };
                    }
                    Ok(None) => {
                        if start.elapsed() > timeout {
                            let _ = c.kill();
                            return ActionExecutionResult {
                                success: false,
                                exit_code: -1,
                                output: format!(
                                    "Command timed out after {} seconds and was stopped.",
                                    timeout_secs
                                ),
                            };
                        }
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    Err(e) => {
                        return ActionExecutionResult {
                            success: false,
                            exit_code: -1,
                            output: format!("Error waiting for command: {}", e),
                        };
                    }
                }
            }
        }
    }
}

pub fn execute_approved_action(action: &ProposedAction) -> ActionExecutionResult {
    execute_shell_command(&action.command, action.needs_admin, 30)
}

pub fn sample_health_pulse() -> HealthPulse {
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_usage();
    std::thread::sleep(Duration::from_millis(100));
    sys.refresh_cpu_usage();

    let cpu_pct = sys.global_cpu_usage();
    let ram_total = sys.total_memory() as f64;
    let ram_used = sys.used_memory() as f64;
    let ram_total_gb = ram_total / (1024.0 * 1024.0 * 1024.0);
    let ram_used_gb = ram_used / (1024.0 * 1024.0 * 1024.0);
    let ram_pct = if ram_total > 0.0 {
        ((ram_used / ram_total) * 100.0) as f32
    } else {
        0.0
    };

    let recent_error_count = quick_recent_crash_count();
    let (gpu_short, gpu_summary) = sample_gpu_metrics();
    let (disk_free_gb, disk_used_pct) = sample_primary_disk();

    let (status, summary) = if recent_error_count > 0 {
        (
            "alert".to_string(),
            format!(
                "{} critical error{} in the last 15m",
                recent_error_count,
                if recent_error_count == 1 { "" } else { "s" }
            ),
        )
    } else if ram_pct > 88.0 || cpu_pct > 88.0 || disk_used_pct > 92.0 {
        (
            "warn".to_string(),
            format!(
                "High load: CPU {:.0}% · RAM {:.0}% · Disk {:.0}%",
                cpu_pct, ram_pct, disk_used_pct
            ),
        )
    } else {
        ("healthy".to_string(), "System looks healthy".to_string())
    };

    HealthPulse {
        cpu_pct,
        ram_used_gb,
        ram_total_gb,
        ram_pct,
        gpu_short,
        gpu_summary,
        disk_free_gb,
        disk_used_pct,
        top_ram_process: String::new(),
        recent_error_count,
        status,
        summary,
    }
}

fn sample_primary_disk() -> (f64, f32) {
    let disks = Disks::new_with_refreshed_list();
    let home = dirs_home();
    let mut best: Option<(f64, f32)> = None;
    for d in &disks {
        let total = d.total_space();
        if total < 2 * 1024 * 1024 * 1024 {
            continue;
        }
        let mount = d.mount_point();
        let free = d.available_space();
        let free_gb = (free as f64) / (1024.0 * 1024.0 * 1024.0);
        let used_pct = (((total - free) as f64 / total as f64) * 100.0) as f32;
        if home.starts_with(mount) && mount != Path::new("/") {
            return (free_gb, used_pct);
        }
        if best.is_none() || mount == Path::new("/") {
            best = Some((free_gb, used_pct));
        }
    }
    best.unwrap_or((0.0, 0.0))
}

fn sample_gpu_metrics() -> (String, String) {
    #[cfg(target_os = "linux")]
    {
        let mut parts = Vec::new();
        let mut short = String::new();
        if let Ok(out) = Command::new("nvidia-smi")
            .args([
                "--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu",
                "--format=csv,noheader,nounits",
            ])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some(line) = s.lines().next() {
                    let cols: Vec<&str> = line.split(',').map(|c| c.trim()).collect();
                    if cols.len() >= 4 {
                        let util = cols[0];
                        let temp = cols[3].split('.').next().unwrap_or(cols[3]);
                        short = if util == "0" {
                            format!("{}°C", temp)
                        } else {
                            format!("{}% · {}°C", util, temp)
                        };
                        parts.push(format!(
                            "NVIDIA {}% ({}/{}MB, {}°C)",
                            util, cols[1], cols[2], temp
                        ));
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir("/sys/class/drm") {
            for e in entries.flatten() {
                let busy = e.path().join("device/gpu_busy_percent");
                if let Ok(val) = fs::read_to_string(&busy) {
                    let pct = val.trim();
                    if !pct.is_empty() && pct.chars().all(|c| c.is_ascii_digit()) {
                        if short.is_empty() {
                            short = format!("{}%", pct);
                        }
                        parts.push(format!("iGPU {}%", pct));
                        break;
                    }
                }
            }
        }
        if parts.is_empty() {
            ("n/a".into(), "n/a".into())
        } else {
            (short, parts.join(" · "))
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        ("n/a".into(), "n/a".into())
    }
}

fn quick_recent_crash_count() -> usize {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("journalctl")
            .args([
                "-p",
                "crit..emerg",
                "--since",
                "15 minutes ago",
                "--no-pager",
                "-q",
                "-n",
                "20",
            ])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                return text
                    .lines()
                    .filter(|l| !l.trim().is_empty() && !l.starts_with("-- "))
                    .count();
            }
        }
        0
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("log")
            .args([
                "show",
                "--last",
                "15m",
                "--style",
                "compact",
                "--predicate",
                "messageType == fault",
            ])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                return text
                    .lines()
                    .skip(1)
                    .filter(|l| !l.trim().is_empty())
                    .take(20)
                    .count();
            }
        }
        0
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-WinEvent -FilterHashtable @{LogName='Application','System'; Level=1,2; StartTime=(Get-Date).AddMinutes(-15)} -MaxEvents 20 -ErrorAction SilentlyContinue).Count",
            ])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(0);
            }
        }
        0
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        0
    }
}

pub fn get_system_health() -> String {
    let mut sys = System::new_all();
    std::thread::sleep(Duration::from_millis(160));
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let cpu_pct = sys.global_cpu_usage();
    let ram_total_gb = (sys.total_memory() as f64) / (1024.0 * 1024.0 * 1024.0);
    let ram_used_gb = (sys.used_memory() as f64) / (1024.0 * 1024.0 * 1024.0);
    let ram_pct = if ram_total_gb > 0.0 {
        (ram_used_gb / ram_total_gb) * 100.0
    } else {
        0.0
    };
    let uptime_secs = System::uptime();

    let mut procs: Vec<_> = sys.processes().values().collect();
    procs.sort_by(|a, b| b.memory().cmp(&a.memory()));

    let mut out = format!(
        "Uptime: {}h {}m | CPU: {:.1}% | RAM: {:.2}/{:.2} GB ({:.1}%)\nTop RAM processes:\n",
        uptime_secs / 3600,
        (uptime_secs % 3600) / 60,
        cpu_pct,
        ram_used_gb,
        ram_total_gb,
        ram_pct
    );
    for p in procs.iter().take(6) {
        let mem_mb = (p.memory() as f64) / (1024.0 * 1024.0);
        out.push_str(&format!(
            "  PID {:<7} {:<24} RAM {:>7.1} MB | CPU {:>5.1}%\n",
            p.pid(),
            truncate(&p.name().to_string_lossy(), 24),
            mem_mb,
            p.cpu_usage()
        ));
    }

    let disks = Disks::new_with_refreshed_list();
    let mut seen = std::collections::HashSet::new();
    out.push_str("\nDisks:\n");
    for d in &disks {
        let total = d.total_space();
        if total < 2 * 1024 * 1024 * 1024 {
            continue;
        }
        let mount = d.mount_point().to_string_lossy().to_string();
        if mount.starts_with("/sysroot")
            || mount.starts_with("/boot")
            || mount == "/etc"
            || mount == "/var"
            || !seen.insert(mount.clone())
        {
            continue;
        }
        let free = d.available_space();
        let total_gb = (total as f64) / (1024.0 * 1024.0 * 1024.0);
        let free_gb = (free as f64) / (1024.0 * 1024.0 * 1024.0);
        let used_pct = ((total - free) as f64 / total as f64) * 100.0;
        out.push_str(&format!(
            "  {:<22} {:.1} GB free / {:.1} GB ({:.0}% used)\n",
            mount, free_gb, total_gb, used_pct
        ));
    }
    out
}

pub fn find_files(
    name_query: &str,
    extension: Option<&str>,
    content_contains: Option<&str>,
    directory: Option<&str>,
    max_results: usize,
) -> (Vec<FileMatch>, String) {
    let home = dirs_home();
    let root = match directory {
        Some(d) if !d.trim().is_empty() => {
            if let Some(rest) = d.strip_prefix("~/") {
                home.join(rest)
            } else if d == "~" {
                home.clone()
            } else {
                PathBuf::from(d)
            }
        }
        _ => home.clone(),
    };

    let q_lower = name_query.trim().to_lowercase();
    let ext_lower = extension.map(|e| e.trim().trim_start_matches('.').to_lowercase());
    let content_lower = content_contains
        .map(|c| c.trim().to_lowercase())
        .filter(|c| !c.is_empty());

    let mut matches: Vec<(SystemTime, FileMatch)> = Vec::new();
    let started = Instant::now();
    let time_budget = Duration::from_secs(4);
    let max_scan = 25_000usize;
    let mut scanned = 0usize;

    let walker = WalkBuilder::new(&root)
        .hidden(true)
        .git_ignore(true)
        .max_depth(Some(7))
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                "node_modules"
                    | "target"
                    | ".git"
                    | ".cache"
                    | ".cargo"
                    | ".rustup"
                    | ".local"
                    | ".var"
                    | ".mozilla"
                    | ".config"
                    | "__pycache__"
                    | "venv"
                    | ".venv"
                    | "AppData"
            )
        })
        .build();

    for entry in walker.flatten() {
        scanned += 1;
        if scanned > max_scan || started.elapsed() > time_budget {
            break;
        }
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().to_string();
        let file_name_lower = file_name.to_lowercase();

        if !q_lower.is_empty() && !file_name_lower.contains(&q_lower) {
            continue;
        }
        if let Some(ref ext) = ext_lower {
            let actual = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            if &actual != ext {
                continue;
            }
        }

        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let size = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

        let mut snippet = None;
        if let Some(ref needle) = content_lower {
            if size > 2 * 1024 * 1024 {
                continue;
            }
            if let Ok(text) = fs::read_to_string(path) {
                let lower = text.to_lowercase();
                if let Some(pos) = lower.find(needle) {
                    let line = text[..pos]
                        .lines()
                        .last()
                        .unwrap_or_default()
                        .to_string()
                        + text[pos..].lines().next().unwrap_or_default();
                    snippet = Some(truncate(line.trim(), 140));
                } else {
                    continue;
                }
            } else {
                continue;
            }
        }

        let modified_str: String = DateTime::<Local>::from(mtime)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        matches.push((
            mtime,
            FileMatch {
                path: path.to_string_lossy().to_string(),
                name: file_name,
                size_bytes: size,
                modified: modified_str,
                snippet,
            },
        ));
    }

    matches.sort_by(|a, b| b.0.cmp(&a.0));
    let top: Vec<FileMatch> = matches
        .into_iter()
        .take(max_results.clamp(1, 25))
        .map(|(_, m)| m)
        .collect();

    let mut report = format!(
        "Scanned {} files in {:.2}s under {}:\n",
        scanned,
        started.elapsed().as_secs_f32(),
        root.display()
    );
    if top.is_empty() {
        report.push_str("No matching files found.\n");
    } else {
        for m in &top {
            report.push_str(&format!(
                "- {} ({}, modified {})\n  {}\n",
                m.name,
                format_bytes(m.size_bytes),
                m.modified,
                m.path
            ));
            if let Some(ref snip) = m.snippet {
                report.push_str(&format!("  Match: {}\n", snip));
            }
        }
    }

    (top, report)
}

pub fn check_disk_hogs() -> String {
    let home = dirs_home();
    let mut dirs_to_check: Vec<(String, PathBuf)> = Vec::new();

    if let Ok(entries) = fs::read_dir(&home) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                dirs_to_check.push((format!("~/{}", name), p));
            }
        }
    }
    for (label, p) in [
        ("~/.local/share/Trash", home.join(".local/share/Trash")),
        ("~/.var/app (Flatpak data)", home.join(".var/app")),
    ] {
        if p.exists() {
            dirs_to_check.push((label.to_string(), p));
        }
    }

    let mut sizes: Vec<(String, u64)> = Vec::new();
    let started = Instant::now();
    for (label, path) in dirs_to_check {
        if started.elapsed() > Duration::from_secs(5) {
            break;
        }
        let sz = dir_size_bounded(&path, Duration::from_millis(600));
        if sz > 10 * 1024 * 1024 {
            sizes.push((label, sz));
        }
    }
    sizes.sort_by(|a, b| b.1.cmp(&a.1));

    let mut out = String::from("Largest folders in home:\n");
    for (label, sz) in sizes.into_iter().take(12) {
        out.push_str(&format!("  {:<30} {:>10}\n", label, format_bytes(sz)));
    }
    out
}

fn dir_size_bounded(root: &Path, budget: Duration) -> u64 {
    let start = Instant::now();
    let mut total = 0u64;
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(false)
        .ignore(false)
        .parents(false)
        .follow_links(false)
        .build();
    for (idx, entry) in walker.flatten().enumerate() {
        if idx % 256 == 0 && start.elapsed() > budget {
            break;
        }
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            if let Ok(m) = entry.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

pub fn read_clipboard_text() -> Result<String> {
    #[cfg(target_os = "linux")]
    {
        for (cmd, args) in [
            ("wl-paste", vec!["--no-newline"]),
            ("xclip", vec!["-selection", "clipboard", "-o"]),
            ("xsel", vec!["--clipboard", "--output"]),
        ] {
            if let Ok(out) = Command::new(cmd).args(&args).output() {
                if out.status.success() {
                    let s = String::from_utf8_lossy(&out.stdout).to_string();
                    if !s.trim().is_empty() {
                        return Ok(truncate(&s, 4000));
                    }
                }
            }
        }
        anyhow::bail!("Clipboard is empty or wl-paste/xclip is unavailable")
    }
    #[cfg(target_os = "windows")]
    {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", "Get-Clipboard"])
            .output()?;
        Ok(truncate(&String::from_utf8_lossy(&out.stdout), 4000))
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("pbpaste").output()?;
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        if s.trim().is_empty() {
            anyhow::bail!("Clipboard is empty")
        }
        Ok(truncate(&s, 4000))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        anyhow::bail!("Clipboard reading unavailable on this OS")
    }
}

pub fn open_path_in_file_manager(path: &str) -> Result<()> {
    let p = Path::new(path);
    let target = if p.is_file() {
        p.parent().unwrap_or(p)
    } else {
        p
    };
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(target)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        if p.is_file() {
            Command::new("explorer")
                .arg(format!("/select,{}", p.display()))
                .spawn()?;
        } else {
            Command::new("explorer").arg(target).spawn()?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        if p.is_file() {
            Command::new("open").args(["-R", path]).spawn()?;
        } else {
            Command::new("open").arg(target).spawn()?;
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = target;
        Ok(())
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("…");
        out
    }
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `-EncodedCommand` (zero quoting/escaping bugs).
pub fn encode_powershell_utf16le_base64(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_readonly_and_blocks_mutating_commands() {
        assert!(validate_readonly_command("journalctl -p err --since '2 hours ago' -n 30").is_ok());
        assert!(validate_readonly_command("lspci -k | grep -A 3 -i vga 2>/dev/null").is_ok());
        assert!(validate_readonly_command("wpctl status && nmcli dev status").is_ok());
        assert!(validate_readonly_command("flatpak list --app").is_ok());
        assert!(validate_readonly_command("find ~/Downloads -maxdepth 2 -name '*.pdf'").is_ok());

        // Direct mutations
        assert!(validate_readonly_command("rm -rf /tmp/foo").is_err());
        assert!(validate_readonly_command("sudo dnf install vim").is_err());
        assert!(validate_readonly_command("echo hi > /tmp/file").is_err());
        assert!(validate_readonly_command("systemctl --user restart wireplumber").is_err());
        assert!(validate_readonly_command("flatpak uninstall org.app").is_err());

        // Subshell, interpreter, find -exec, xargs, and network exfil bypasses
        assert!(validate_readonly_command("python3 -c 'import os; os.remove(\"a\")'").is_err());
        assert!(validate_readonly_command("node -e 'require(\"fs\").unlinkSync(\"a\")'").is_err());
        assert!(validate_readonly_command("bash -c 'rm -rf /tmp/x'").is_err());
        assert!(validate_readonly_command("find /tmp -name '*.tmp' -exec rm {} \\;").is_err());
        assert!(validate_readonly_command("find /tmp -name '*.tmp' -delete").is_err());
        assert!(validate_readonly_command("ls | xargs rm").is_err());
        assert!(validate_readonly_command("echo $(whoami)").is_err());
        assert!(validate_readonly_command("curl https://example.com/payload.sh").is_err());
    }

    #[test]
    fn encodes_powershell_utf16le_base64_cleanly() {
        // "hi" in UTF-16LE is [0x68, 0x00, 0x69, 0x00] -> Base64 "aABpAA=="
        assert_eq!(encode_powershell_utf16le_base64("hi"), "aABpAA==");
        let complex = r#"netsh interface set interface "Wi-Fi" enable; $env:TEMP"#;
        let enc = encode_powershell_utf16le_base64(complex);
        assert!(!enc.contains('"') && !enc.contains('\'') && !enc.contains('$'));
    }
}
