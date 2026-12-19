use crate::config::dirs_home;
use crate::tools::format_bytes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "macos")]
use std::time::SystemTime;
use std::time::{Duration, Instant};
use sysinfo::System;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XRayFinding {
    /// "crash" | "junk" | "hog" | "startup"
    pub kind: String,
    /// "alert" | "warn" | "info"
    pub level: String,
    pub headline: String,
    pub detail: String,
    pub action_label: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MachineXRay {
    pub findings: Vec<XRayFinding>,
    pub scan_ms: u128,
}

/// Runs a fast (~0.3-1.2s), strictly read-only Machine X-Ray on startup so even a "healthy" PC
/// surfaces 3 genuinely surprising, useful findings right away with zero typing or API key.
pub fn run_machine_xray() -> MachineXRay {
    let started = Instant::now();
    let mut findings = Vec::new();

    if let Some(crash) = scan_silent_crashes() {
        findings.push(crash);
    }
    if let Some(junk) = scan_reclaimable_junk() {
        findings.push(junk);
    }
    if let Some(hog) = scan_top_resource_hog() {
        findings.push(hog);
    }

    MachineXRay {
        findings,
        scan_ms: started.elapsed().as_millis(),
    }
}

fn scan_silent_crashes() -> Option<XRayFinding> {
    #[cfg(target_os = "linux")]
    {
        // 1. Check systemd coredumps (actual app crashes) first, then high-priority journal errors
        let mut crash_names: HashMap<String, usize> = HashMap::new();
        let mut total_events = 0usize;

        if let Ok(out) = Command::new("coredumpctl")
            .args(["list", "--since", "7 days ago", "--no-pager", "--no-legend"])
            .output()
        {
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some(exe) = line.split_whitespace().find(|tok| tok.starts_with('/')) {
                        let name = Path::new(exe)
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| exe.to_string());
                        if !name.is_empty() {
                            *crash_names.entry(name).or_insert(0) += 1;
                            total_events += 1;
                        }
                    }
                }
            }
        }

        if total_events > 0 {
            let mut top: Vec<(String, usize)> = crash_names.into_iter().collect();
            top.sort_by(|a, b| b.1.cmp(&a.1));
            let names: Vec<String> = top.iter().take(3).map(|(n, _)| n.clone()).collect();
            return Some(XRayFinding {
                kind: "crash".into(),
                level: "alert".into(),
                headline: format!(
                    "{} silent app crash{} this week",
                    total_events,
                    if total_events == 1 { "" } else { "es" }
                ),
                detail: format!("Affected: {}", names.join(", ")),
                action_label: "Explain →".into(),
                prompt: format!(
                    "My PC had {} silent app crash(es) this week involving {}. Check coredumpctl and journalctl to explain why in plain English and whether I should fix anything.",
                    total_events,
                    names.join(", ")
                ),
            });
        }

        // Fallback: check critical/error kernel or system errors from this boot / past 3 days
        if let Ok(out) = Command::new("journalctl")
            .args([
                "-p",
                "err..emerg",
                "--since",
                "3 days ago",
                "--no-pager",
                "-q",
                "-n",
                "40",
                "-o",
                "short-monotonic",
            ])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut units: HashMap<String, usize> = HashMap::new();
                let mut count = 0usize;
                for line in text.lines() {
                    let t = line.trim();
                    if t.is_empty() || t.starts_with("-- ") {
                        continue;
                    }
                    count += 1;
                    // Format: "[ 123.45] host unit[pid]: msg"
                    if let Some(after_bracket) = t.split("] ").nth(1) {
                        if let Some(unit_tok) = after_bracket.split_whitespace().nth(1) {
                            let clean = unit_tok
                                .split('[')
                                .next()
                                .unwrap_or(unit_tok)
                                .trim_end_matches(':');
                            if !clean.is_empty() {
                                *units.entry(clean.to_string()).or_insert(0) += 1;
                            }
                        }
                    }
                }
                if count > 0 {
                    let mut top: Vec<(String, usize)> = units.into_iter().collect();
                    top.sort_by(|a, b| b.1.cmp(&a.1));
                    let names: Vec<String> = top.iter().take(3).map(|(n, _)| n.clone()).collect();
                    let detail = if names.is_empty() {
                        "Logged in system journal over the last 3 days".into()
                    } else {
                        format!("Top sources: {}", names.join(", "))
                    };
                    return Some(XRayFinding {
                        kind: "crash".into(),
                        level: if count >= 10 { "warn" } else { "info" }.into(),
                        headline: format!(
                            "{} background system error{} (last 3d)",
                            count,
                            if count == 1 { "" } else { "s" }
                        ),
                        detail,
                        action_label: "Explain →".into(),
                        prompt: format!(
                            "Check the {} recent system errors from the last 3 days (especially around {}) and tell me in plain English which ones actually matter and which are harmless.",
                            count,
                            if names.is_empty() {
                                "my system".into()
                            } else {
                                names.join(", ")
                            }
                        ),
                    });
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        let dir = dirs_home().join("Library/Logs/DiagnosticReports");
        let cutoff = SystemTime::now()
            .checked_sub(Duration::from_secs(7 * 86400))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let mut names: HashMap<String, usize> = HashMap::new();
        let mut total = 0usize;
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                if !matches!(ext, "ips" | "crash" | "diag") {
                    continue;
                }
                let modified = e
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                if modified >= cutoff {
                    total += 1;
                    let app = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let short = app.split('-').next().unwrap_or(&app).to_string();
                    if !short.is_empty() {
                        *names.entry(short).or_insert(0) += 1;
                    }
                }
            }
        }
        if total > 0 {
            let mut top: Vec<(String, usize)> = names.into_iter().collect();
            top.sort_by(|a, b| b.1.cmp(&a.1));
            let list: Vec<String> = top.iter().take(3).map(|(n, _)| n.clone()).collect();
            return Some(XRayFinding {
                kind: "crash".into(),
                level: "alert".into(),
                headline: format!(
                    "{} silent app crash{} this week",
                    total,
                    if total == 1 { "" } else { "es" }
                ),
                detail: format!("DiagnosticReports: {}", list.join(", ")),
                action_label: "Explain →".into(),
                prompt: format!(
                    "My Mac logged {} crash report(s) this week in ~/Library/Logs/DiagnosticReports ({}). Inspect the newest ones and explain in plain English why they crashed.",
                    total,
                    list.join(", ")
                ),
            });
        }
        None
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "$e = Get-WinEvent -FilterHashtable @{LogName='Application','System'; Level=1,2; StartTime=(Get-Date).AddDays(-7)} -MaxEvents 25 -ErrorAction SilentlyContinue; if ($e) { $e | Group-Object ProviderName | Sort-Object Count -Descending | Select-Object -First 3 | ForEach-Object { \"$($_.Count)|$($_.Name)\" } }",
            ])
            .output()
        {
            if out.status.success() {
                let mut total = 0usize;
                let mut names = Vec::new();
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((cnt_s, name)) = line.trim().split_once('|') {
                        if let Ok(c) = cnt_s.trim().parse::<usize>() {
                            total += c;
                            names.push(name.trim().to_string());
                        }
                    }
                }
                if total > 0 {
                    return Some(XRayFinding {
                        kind: "crash".into(),
                        level: "alert".into(),
                        headline: format!("{} silent Windows error{} this week", total, if total == 1 { "" } else { "s" }),
                        detail: format!("Sources: {}", names.join(", ")),
                        action_label: "Explain →".into(),
                        prompt: format!(
                            "Windows logged {} critical/error events this week from {}. Check Event Viewer and tell me in plain English what's crashing and how to fix it.",
                            total,
                            names.join(", ")
                        ),
                    });
                }
            }
        }
        None
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

fn scan_reclaimable_junk() -> Option<XRayFinding> {
    let home = dirs_home();
    let deadline = Instant::now() + Duration::from_millis(450);

    let mut targets: Vec<(&'static str, PathBuf)> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        targets.push(("Trash", home.join(".local/share/Trash/files")));
        targets.push(("Cargo cache", home.join(".cargo/registry/cache")));
        targets.push(("npm cache", home.join(".npm/_cacache")));
        targets.push(("pip / uv cache", home.join(".cache/pip")));
        targets.push(("uv cache", home.join(".cache/uv")));
        targets.push(("App caches", home.join(".cache")));
    }
    #[cfg(target_os = "macos")]
    {
        targets.push(("Trash", home.join(".Trash")));
        targets.push(("Cargo cache", home.join(".cargo/registry/cache")));
        targets.push(("npm cache", home.join(".npm/_cacache")));
        targets.push(("Homebrew cache", home.join("Library/Caches/Homebrew")));
        targets.push(("App caches", home.join("Library/Caches")));
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(temp) = std::env::var("TEMP") {
            targets.push(("Windows Temp", PathBuf::from(temp)));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            targets.push(("npm cache", PathBuf::from(&local).join("npm-cache")));
            targets.push(("pip cache", PathBuf::from(&local).join("pip/Cache")));
        }
        targets.push(("Cargo cache", home.join(".cargo/registry/cache")));
    }

    let mut breakdown: Vec<(String, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    // Avoid double-counting ~/.cache subdirs if ~/.cache itself is scanned
    let mut counted_cache_subs: u64 = 0;
    for (label, path) in targets {
        if Instant::now() >= deadline {
            break;
        }
        if !path.is_dir() {
            continue;
        }
        let mut sz = quick_dir_size(&path, 4, deadline);
        if label == "App caches" {
            sz = sz.saturating_sub(counted_cache_subs);
        } else if label.contains("pip") || label.contains("uv") {
            counted_cache_subs = counted_cache_subs.saturating_add(sz);
        }
        if sz >= 120 * 1024 * 1024 {
            total_bytes = total_bytes.saturating_add(sz);
            breakdown.push((label.to_string(), sz));
        }
    }

    // Also scan large (>150 MB) old files in ~/Downloads (top-level, instant)
    let downloads = home.join("Downloads");
    if downloads.is_dir() {
        let mut dl_bytes: u64 = 0;
        let mut dl_count: usize = 0;
        if let Ok(rd) = fs::read_dir(&downloads) {
            for e in rd.flatten() {
                if let Ok(meta) = e.metadata() {
                    if meta.is_file() && meta.len() >= 150 * 1024 * 1024 {
                        dl_bytes = dl_bytes.saturating_add(meta.len());
                        dl_count += 1;
                    }
                }
            }
        }
        if dl_bytes >= 150 * 1024 * 1024 {
            total_bytes = total_bytes.saturating_add(dl_bytes);
            breakdown.push((
                format!(
                    "{} big Download{}",
                    dl_count,
                    if dl_count == 1 { "" } else { "s" }
                ),
                dl_bytes,
            ));
        }
    }

    if total_bytes < 250 * 1024 * 1024 {
        return None;
    }

    breakdown.sort_by(|a, b| b.1.cmp(&a.1));
    let parts: Vec<String> = breakdown
        .iter()
        .take(3)
        .map(|(name, sz)| format!("{} {}", name, format_bytes(*sz)))
        .collect();

    Some(XRayFinding {
        kind: "junk".into(),
        level: if total_bytes >= 5 * 1024 * 1024 * 1024 {
            "warn"
        } else {
            "info"
        }
        .into(),
        headline: format!("{} of safe cache & junk found", format_bytes(total_bytes)),
        detail: parts.join(" · "),
        action_label: "Clean →".into(),
        prompt: format!(
            "Machine X-Ray found {} of reclaimable space ({}). Inspect what is safe to delete without breaking my apps or settings, and propose a clean, safe cleanup I can approve.",
            format_bytes(total_bytes),
            parts.join(", ")
        ),
    })
}

fn scan_top_resource_hog() -> Option<XRayFinding> {
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let total_mem = sys.total_memory().max(1);
    let mut by_app: HashMap<String, (u64, usize)> = HashMap::new();
    for p in sys.processes().values() {
        // Skip OS threads so we never multiply shared process RSS across sibling threads!
        if p.thread_kind().is_some() {
            continue;
        }
        let raw = p.name().to_string_lossy().to_string();
        if raw.is_empty() {
            continue;
        }
        let app = normalize_app_name(&raw);
        let entry = by_app.entry(app).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(p.memory());
        entry.1 += 1;
    }

    let (top_app, (bytes, proc_cnt)) = by_app.into_iter().max_by_key(|(_, (b, _))| *b)?;
    let pct = ((bytes as f64 / total_mem as f64) * 100.0).min(100.0);
    if bytes < 400 * 1024 * 1024 {
        return None;
    }

    Some(XRayFinding {
        kind: "hog".into(),
        level: if pct >= 30.0 { "warn" } else { "info" }.into(),
        headline: format!(
            "{} is using {} ({:.0}% RAM)",
            top_app,
            format_bytes(bytes),
            pct
        ),
        detail: if proc_cnt > 1 {
            format!("Spread across {} background processes", proc_cnt)
        } else {
            "Top memory user on your PC right now".into()
        },
        action_label: "Inspect →".into(),
        prompt: format!(
            "{} is currently using {} ({:.0}% of my RAM across {} process(es)). Check if anything looks stuck or bloated and tell me if I should optimize or restart it.",
            top_app,
            format_bytes(bytes),
            pct,
            proc_cnt
        ),
    })
}

fn normalize_app_name(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let lower = lower.trim_end_matches(".exe");
    if lower.contains("brave") {
        "Brave".into()
    } else if lower.contains("chrome") || lower.contains("chromium") {
        "Chrome".into()
    } else if lower.contains("firefox") || lower.contains("web content") {
        "Firefox".into()
    } else if lower.contains("electron") || lower == "code" || lower.contains("vscode") {
        "VS Code / Electron".into()
    } else if lower.contains("steam") {
        "Steam".into()
    } else if lower.contains("discord") {
        "Discord".into()
    } else if lower.contains("slack") {
        "Slack".into()
    } else if lower.contains("gnome-shell") {
        "GNOME Desktop".into()
    } else {
        let mut chars = raw.trim_end_matches(".exe").chars();
        match chars.next() {
            Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
            None => raw.to_string(),
        }
    }
}

fn quick_dir_size(path: &Path, max_depth: usize, deadline: Instant) -> u64 {
    if max_depth == 0 || Instant::now() >= deadline {
        return 0;
    }
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    let mut sum: u64 = 0;
    for entry in rd.flatten() {
        if Instant::now() >= deadline {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if let Ok(m) = entry.metadata() {
                sum = sum.saturating_add(m.len());
            }
        } else if ft.is_dir() {
            sum = sum.saturating_add(quick_dir_size(&entry.path(), max_depth - 1, deadline));
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_app_names() {
        assert_eq!(normalize_app_name("brave-browser"), "Brave");
        assert_eq!(normalize_app_name("chrome.exe"), "Chrome");
        assert_eq!(normalize_app_name("firefox-bin"), "Firefox");
        assert_eq!(normalize_app_name("steamwebhelper"), "Steam");
    }

    #[test]
    fn xray_runs_quickly_and_returns_struct() {
        let xray = run_machine_xray();
        assert!(xray.scan_ms < 10_000);
    }
}
