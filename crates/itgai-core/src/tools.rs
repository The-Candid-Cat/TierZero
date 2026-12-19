use crate::config::dirs_home;
use anyhow::Result;
use chrono::{DateTime, Local};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use sysinfo::{Disks, System};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthPulse {
    pub cpu_pct: f32,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_pct: f32,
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
    pub command: String,
    /// "low" | "medium" | "high"
    pub risk_level: String,
    pub needs_admin: bool,
    pub undo_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionExecutionResult {
    pub success: bool,
    pub exit_code: i32,
    pub output: String,
}

pub fn sample_health_pulse() -> HealthPulse {
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_usage();
    std::thread::sleep(Duration::from_millis(120));
    sys.refresh_cpu_usage();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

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

    let top_ram_process = sys
        .processes()
        .values()
        .max_by_key(|p| p.memory())
        .map(|p| {
            format!(
                "{} ({:.1} GB)",
                p.name().to_string_lossy(),
                (p.memory() as f64) / (1024.0 * 1024.0 * 1024.0)
            )
        })
        .unwrap_or_else(|| "none".into());

    let recent_error_count = quick_recent_crash_count();

    let (status, summary) = if recent_error_count > 0 {
        (
            "alert".to_string(),
            format!(
                "{} crash/critical event{} in the last 15m",
                recent_error_count,
                if recent_error_count == 1 { "" } else { "s" }
            ),
        )
    } else if ram_pct > 85.0 || cpu_pct > 85.0 {
        (
            "warn".to_string(),
            format!("High load: CPU {:.0}% · RAM {:.0}%", cpu_pct, ram_pct),
        )
    } else {
        ("healthy".to_string(), "Everything looks healthy".to_string())
    };

    HealthPulse {
        cpu_pct,
        ram_used_gb,
        ram_total_gb,
        ram_pct,
        top_ram_process,
        recent_error_count,
        status,
        summary,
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
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

pub fn get_system_health() -> String {
    let mut sys = System::new_all();
    std::thread::sleep(Duration::from_millis(180));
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
    let swap_total_gb = (sys.total_swap() as f64) / (1024.0 * 1024.0 * 1024.0);
    let swap_used_gb = (sys.used_swap() as f64) / (1024.0 * 1024.0 * 1024.0);
    let uptime_secs = System::uptime();
    let uptime_hours = uptime_secs / 3600;
    let uptime_mins = (uptime_secs % 3600) / 60;

    let mut procs: Vec<_> = sys.processes().values().collect();
    procs.sort_by(|a, b| b.memory().cmp(&a.memory()));

    let mut out = format!(
        "=== SYSTEM HEALTH ===\n\
         Uptime: {}h {}m\n\
         CPU Usage: {:.1}%\n\
         RAM: {:.2} GB / {:.2} GB ({:.1}%)\n\
         Swap: {:.2} GB / {:.2} GB\n\n\
         Top 8 Processes by RAM:\n",
        uptime_hours, uptime_mins, cpu_pct, ram_used_gb, ram_total_gb, ram_pct, swap_used_gb, swap_total_gb
    );
    for p in procs.iter().take(8) {
        let mem_mb = (p.memory() as f64) / (1024.0 * 1024.0);
        out.push_str(&format!(
            "  PID {:<7} {:<24} RAM: {:>7.1} MB | CPU: {:>5.1}%\n",
            p.pid(),
            truncate(&p.name().to_string_lossy(), 24),
            mem_mb,
            p.cpu_usage()
        ));
    }

    procs.sort_by(|a, b| {
        b.cpu_usage()
            .partial_cmp(&a.cpu_usage())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out.push_str("\nTop 5 Processes by CPU:\n");
    for p in procs.iter().take(5) {
        let mem_mb = (p.memory() as f64) / (1024.0 * 1024.0);
        out.push_str(&format!(
            "  PID {:<7} {:<24} CPU: {:>5.1}% | RAM: {:>7.1} MB\n",
            p.pid(),
            truncate(&p.name().to_string_lossy(), 24),
            p.cpu_usage(),
            mem_mb
        ));
    }

    let disks = Disks::new_with_refreshed_list();
    let mut seen = std::collections::HashSet::new();
    out.push_str("\nDisk Space:\n");
    for d in &disks {
        let total = d.total_space();
        if total < 1024 * 1024 * 1024 {
            continue;
        }
        let mount = d.mount_point().to_string_lossy().to_string();
        if mount.starts_with("/sysroot") || !seen.insert(mount.clone()) {
            continue;
        }
        let free = d.available_space();
        let total_gb = (total as f64) / (1024.0 * 1024.0 * 1024.0);
        let free_gb = (free as f64) / (1024.0 * 1024.0 * 1024.0);
        let used_pct = ((total - free) as f64 / total as f64) * 100.0;
        out.push_str(&format!(
            "  {:<20} {:.1} GB free / {:.1} GB ({:.0}% used)\n",
            mount, free_gb, total_gb, used_pct
        ));
    }
    out
}

pub fn get_recent_crashes(hours: u32) -> String {
    let hours = hours.clamp(1, 72);
    #[cfg(target_os = "linux")]
    {
        let since = format!("{} hours ago", hours);
        let mut out = format!("=== RECENT CRASHES & ERRORS (last {}h) ===\n", hours);

        // 1. OOM / Segfault / Kernel kills
        let oom = run_cmd_capture(
            "journalctl",
            &[
                "--since",
                &since,
                "-g",
                "Out of memory|Killed process|segfault|oom-kill|traps:|general protection",
                "--no-pager",
                "-n",
                "25",
            ],
        );
        out.push_str("\n--- OOM Kills & Segfaults ---\n");
        if oom.trim().is_empty() || oom.contains("-- No entries --") {
            out.push_str("None detected.\n");
        } else {
            out.push_str(&truncate(&oom, 2500));
            out.push('\n');
        }

        // 2. Coredumps
        let dumps = run_cmd_capture("coredumpctl", &["list", "--no-pager", "-n", "10"]);
        out.push_str("\n--- Recent App Coredumps ---\n");
        if dumps.trim().is_empty() || dumps.contains("No coredumps found") {
            out.push_str("None recorded.\n");
        } else {
            out.push_str(&truncate(&dumps, 2000));
            out.push('\n');
        }

        // 3. Failed systemd services (system & user)
        let failed_sys = run_cmd_capture(
            "systemctl",
            &["--failed", "--no-pager", "--plain", "--no-legend"],
        );
        let failed_usr = run_cmd_capture(
            "systemctl",
            &["--user", "--failed", "--no-pager", "--plain", "--no-legend"],
        );
        out.push_str("\n--- Failed Services ---\n");
        if failed_sys.trim().is_empty() && failed_usr.trim().is_empty() {
            out.push_str("No failed system or user services.\n");
        } else {
            if !failed_sys.trim().is_empty() {
                out.push_str("System:\n");
                out.push_str(&truncate(&failed_sys, 1000));
                out.push('\n');
            }
            if !failed_usr.trim().is_empty() {
                out.push_str("User:\n");
                out.push_str(&truncate(&failed_usr, 1000));
                out.push('\n');
            }
        }

        // 4. Recent journal errors (user + system)
        let errs = run_cmd_capture(
            "journalctl",
            &[
                "-p",
                "err..emerg",
                "--since",
                &since,
                "--no-pager",
                "-n",
                "40",
            ],
        );
        out.push_str("\n--- Recent System/App Error Logs ---\n");
        if errs.trim().is_empty() || errs.contains("-- No entries --") {
            out.push_str("No error-level journal entries.\n");
        } else {
            out.push_str(&truncate(&errs, 4000));
            out.push('\n');
        }

        out
    }

    #[cfg(target_os = "windows")]
    {
        let script = format!(
            "$since = (Get-Date).AddHours(-{}); \
             Get-WinEvent -FilterHashtable @{{LogName='Application','System'; Level=1,2; StartTime=$since}} -MaxEvents 35 -ErrorAction SilentlyContinue | \
             Format-Table TimeCreated, LogName, ProviderName, Message -Wrap -AutoSize | Out-String -Width 160",
            hours
        );
        let res = run_cmd_capture("powershell", &["-NoProfile", "-Command", &script]);
        if res.trim().is_empty() {
            format!(
                "=== RECENT CRASHES & ERRORS (last {}h) ===\nNo Application or System error events found.",
                hours
            )
        } else {
            format!(
                "=== RECENT CRASHES & ERRORS (last {}h) ===\n{}",
                hours,
                truncate(&res, 5000)
            )
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        format!(
            "=== RECENT CRASHES & ERRORS (last {}h) ===\nLog inspection not configured for this OS.",
            hours
        )
    }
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
        "=== FILE SEARCH (scanned {} files in {:.2}s under {}) ===\n",
        scanned,
        started.elapsed().as_secs_f32(),
        root.display()
    );
    if top.is_empty() {
        report.push_str("No matching files found.\n");
    } else {
        for m in &top {
            report.push_str(&format!(
                "- {} ({}, modified {})\n  Path: {}\n",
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
    let extra = [
        ("~/.local/share/Trash", home.join(".local/share/Trash")),
        ("~/.var/app (Flatpak data)", home.join(".var/app")),
    ];
    for (label, p) in extra {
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
        let sz = dir_size_bounded(&path, Duration::from_millis(650));
        if sz > 10 * 1024 * 1024 {
            // > 10 MB
            sizes.push((label, sz));
        }
    }
    sizes.sort_by(|a, b| b.1.cmp(&a.1));

    let mut out = String::from("=== LARGEST FOLDERS IN HOME ===\n");
    if sizes.is_empty() {
        out.push_str("No folders over 10 MB found.\n");
    } else {
        for (label, sz) in sizes.into_iter().take(15) {
            out.push_str(&format!("  {:<30} {:>10}\n", label, format_bytes(sz)));
        }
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

pub fn check_network_and_audio() -> String {
    #[cfg(target_os = "linux")]
    {
        let mut out = String::from("=== NETWORK & AUDIO DIAGNOSTICS ===\n");

        out.push_str("\n--- Network Interfaces ---\n");
        let ip = run_cmd_capture("ip", &["-brief", "addr"]);
        out.push_str(if ip.trim().is_empty() {
            "Unavailable\n"
        } else {
            &ip
        });

        let nm = run_cmd_capture("nmcli", &["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "dev"]);
        if !nm.trim().is_empty() {
            out.push_str("\n--- NetworkManager Devices ---\n");
            out.push_str(&nm);
        }

        let ping = run_cmd_capture("ping", &["-c", "1", "-W", "2", "1.1.1.1"]);
        out.push_str("\n--- Internet Reachability (1.1.1.1) ---\n");
        if ping.contains("1 received") || ping.contains("1 packets received") {
            out.push_str("Online (1.1.1.1 reachable)\n");
        } else {
            out.push_str("Ping failed or blocked.\n");
        }

        let dns = run_cmd_capture("getent", &["hosts", "anthropic.com"]);
        out.push_str("--- DNS Resolution ---\n");
        if dns.trim().is_empty() {
            out.push_str("DNS lookup failed.\n");
        } else {
            out.push_str("DNS OK\n");
        }

        let ts = run_cmd_capture("tailscale", &["status", "--peers=false"]);
        if !ts.trim().is_empty() {
            out.push_str("\n--- Tailscale ---\n");
            out.push_str(&truncate(&ts, 500));
            out.push('\n');
        }

        out.push_str("\n--- Audio (PipeWire / PulseAudio) ---\n");
        let wp = run_cmd_capture("wpctl", &["status"]);
        if !wp.trim().is_empty() {
            out.push_str(&truncate(&wp, 2000));
            out.push('\n');
        } else {
            let pa = run_cmd_capture("pactl", &["info"]);
            out.push_str(if pa.trim().is_empty() {
                "No wpctl/pactl audio status available.\n"
            } else {
                &pa
            });
        }

        out
    }

    #[cfg(target_os = "windows")]
    {
        let mut out = String::from("=== NETWORK & AUDIO DIAGNOSTICS ===\n");
        let net = run_cmd_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "Get-NetIPAddress -AddressFamily IPv4 | Where-Object {$_.InterfaceAlias -notlike '*Loopback*'} | Select-Object InterfaceAlias,IPAddress | Format-Table -AutoSize | Out-String",
            ],
        );
        out.push_str(&net);
        let audio = run_cmd_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_SoundDevice | Select-Object Name,Status | Format-Table -AutoSize | Out-String",
            ],
        );
        out.push_str("\n--- Audio Devices ---\n");
        out.push_str(&audio);
        out
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        "Network & audio diagnostics not configured for this OS.".into()
    }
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
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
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
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = target;
        Ok(())
    }
}

/// Executes an explicitly user-approved action with a 30-second timeout.
pub fn execute_approved_action(action: &ProposedAction) -> ActionExecutionResult {
    #[cfg(target_os = "linux")]
    let mut child = if action.needs_admin {
        Command::new("pkexec")
            .args(["sh", "-c", &action.command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    } else {
        Command::new("sh")
            .args(["-c", &action.command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };

    #[cfg(target_os = "windows")]
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-Command", &action.command])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let mut child = Command::new("sh")
        .args(["-c", &action.command])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();

    match child {
        Err(e) => ActionExecutionResult {
            success: false,
            exit_code: -1,
            output: format!("Failed to start command: {}", e),
        },
        Ok(ref mut c) => {
            let start = Instant::now();
            let timeout = Duration::from_secs(30);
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
                            (false, false) => format!("{}\n[stderr]\n{}", stdout.trim(), stderr.trim()),
                            (true, true) => "(command completed with no output)".into(),
                        };
                        return ActionExecutionResult {
                            success: status.success(),
                            exit_code: status.code().unwrap_or(-1),
                            output: truncate(&combined, 4000),
                        };
                    }
                    Ok(None) => {
                        if start.elapsed() > timeout {
                            let _ = c.kill();
                            return ActionExecutionResult {
                                success: false,
                                exit_code: -1,
                                output: "Command timed out after 30 seconds and was stopped.".into(),
                            };
                        }
                        std::thread::sleep(Duration::from_millis(50));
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

fn run_cmd_capture(cmd: &str, args: &[&str]) -> String {
    match Command::new(cmd).args(args).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stdout.trim().is_empty() {
                stdout.into_owned()
            } else {
                stderr.into_owned()
            }
        }
        Err(_) => String::new(),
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
