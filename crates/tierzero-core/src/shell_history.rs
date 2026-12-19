use crate::config::dirs_home;
use crate::redact::redact_secrets;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellHistoryEntry {
    pub shell: String,
    pub timestamp: Option<DateTime<Utc>>,
    pub display_time: String,
    pub command: String,
}

#[derive(Debug, Clone)]
pub struct ShellHistoryReport {
    pub entries: Vec<ShellHistoryEntry>,
    pub detected_shells: Vec<String>,
    pub has_timestamps: bool,
    pub note: String,
}

/// Reads recent terminal command history across bash, zsh, fish (Linux) and PowerShell (Windows),
/// filtered to the past `days` when shell timestamps exist, and always redacted for secrets.
pub fn load_shell_history(days: u32, max_entries: usize, redact: bool) -> ShellHistoryReport {
    let mut entries: Vec<ShellHistoryEntry> = Vec::new();
    let mut detected_shells: Vec<String> = Vec::new();
    let mut any_timestamps = false;

    let cutoff = if days == 0 {
        None
    } else {
        Some(Utc::now() - chrono::Duration::days(days as i64))
    };

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let home = dirs_home();

        // 1. Bash (~/.bash_history)
        let bash_path = home.join(".bash_history");
        if let Ok(raw) = fs::read_to_string(&bash_path) {
            detected_shells.push("bash".into());
            let (parsed, has_ts) = parse_bash_history(&raw);
            if has_ts {
                any_timestamps = true;
            }
            entries.extend(parsed);
        }

        // 2. Zsh (~/.zsh_history)
        let zsh_path = home.join(".zsh_history");
        if let Ok(bytes) = fs::read(&zsh_path) {
            detected_shells.push("zsh".into());
            let raw = String::from_utf8_lossy(&bytes);
            let (parsed, has_ts) = parse_zsh_history(&raw);
            if has_ts {
                any_timestamps = true;
            }
            entries.extend(parsed);
        }

        // 3. Fish (~/.local/share/fish/fish_history)
        let fish_path = home.join(".local/share/fish/fish_history");
        if let Ok(raw) = fs::read_to_string(&fish_path) {
            detected_shells.push("fish".into());
            let (parsed, has_ts) = parse_fish_history(&raw);
            if has_ts {
                any_timestamps = true;
            }
            entries.extend(parsed);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let ps_path = PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("PowerShell")
                .join("PSReadLine")
                .join("ConsoleHost_history.txt");
            if let Ok(raw) = fs::read_to_string(&ps_path) {
                detected_shells.push("PowerShell".into());
                for line in raw.lines() {
                    let cmd = line.trim();
                    if !cmd.is_empty() {
                        entries.push(ShellHistoryEntry {
                            shell: "PowerShell".into(),
                            timestamp: None,
                            display_time: "recent (no timestamp)".into(),
                            command: cmd.to_string(),
                        });
                    }
                }
            }
        }
    }

    // Filter by cutoff when timestamps exist (preserve untimestamped recent entries)
    if let Some(cut) = cutoff {
        entries.retain(|e| match e.timestamp {
            Some(ts) => ts >= cut,
            None => true,
        });
    }

    // Reverse so newest commands come first, then cap
    entries.reverse();
    entries.truncate(max_entries.clamp(10, 500));

    if redact {
        for e in &mut entries {
            let (clean, _) = redact_secrets(&e.command);
            e.command = clean;
        }
    }

    let note = if detected_shells.is_empty() {
        "No local shell history files found yet.".into()
    } else if !any_timestamps {
        format!(
            "Showing recent commands from {} (your shell does not save dates/times per command yet, so showing newest entries in order).",
            detected_shells.join(", ")
        )
    } else {
        format!(
            "Showing commands from {} (past {} days, secrets auto-redacted).",
            detected_shells.join(", "),
            if days == 0 { "all".into() } else { days.to_string() }
        )
    };

    ShellHistoryReport {
        entries,
        detected_shells,
        has_timestamps: any_timestamps,
        note,
    }
}

pub fn shell_history_prompt_context(limit: usize, redact: bool) -> String {
    let rep = load_shell_history(7, limit, redact);
    if rep.entries.is_empty() {
        return "No recent user terminal commands detected.\n".into();
    }
    let mut out = String::new();
    for e in rep.entries.iter().take(limit) {
        out.push_str(&format!("- [{} | {}] `{}`\n", e.shell, e.display_time, e.command));
    }
    out
}

fn parse_bash_history(raw: &str) -> (Vec<ShellHistoryEntry>, bool) {
    let mut out = Vec::new();
    let mut pending_ts: Option<DateTime<Utc>> = None;
    let mut has_ts = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            if rest.len() >= 9 && rest.len() <= 11 && rest.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(secs) = rest.parse::<i64>() {
                    if let Some(dt) = DateTime::<Utc>::from_timestamp(secs, 0) {
                        pending_ts = Some(dt);
                        has_ts = true;
                        continue;
                    }
                }
            }
        }
        let ts = pending_ts.take();
        let display_time = ts
            .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "no timestamp".into());
        out.push(ShellHistoryEntry {
            shell: "bash".into(),
            timestamp: ts,
            display_time,
            command: trimmed.to_string(),
        });
    }
    (out, has_ts)
}

fn parse_zsh_history(raw: &str) -> (Vec<ShellHistoryEntry>, bool) {
    let mut out = Vec::new();
    let mut has_ts = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(": ") {
            if let Some((meta, cmd)) = rest.split_once(';') {
                let ts_str = meta.split(':').next().unwrap_or("");
                let ts = ts_str
                    .parse::<i64>()
                    .ok()
                    .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
                if ts.is_some() {
                    has_ts = true;
                }
                let display_time = ts
                    .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_else(|| "no timestamp".into());
                out.push(ShellHistoryEntry {
                    shell: "zsh".into(),
                    timestamp: ts,
                    display_time,
                    command: cmd.trim().to_string(),
                });
                continue;
            }
        }
        out.push(ShellHistoryEntry {
            shell: "zsh".into(),
            timestamp: None,
            display_time: "no timestamp".into(),
            command: trimmed.to_string(),
        });
    }
    (out, has_ts)
}

fn parse_fish_history(raw: &str) -> (Vec<ShellHistoryEntry>, bool) {
    let mut out = Vec::new();
    let mut has_ts = false;
    let mut current_cmd: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(cmd) = trimmed.strip_prefix("- cmd: ") {
            if let Some(prev) = current_cmd.take() {
                out.push(ShellHistoryEntry {
                    shell: "fish".into(),
                    timestamp: None,
                    display_time: "no timestamp".into(),
                    command: prev,
                });
            }
            current_cmd = Some(cmd.to_string());
        } else if let Some(when) = trimmed.strip_prefix("when: ") {
            if let Some(cmd) = current_cmd.take() {
                let ts = when
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
                if ts.is_some() {
                    has_ts = true;
                }
                let display_time = ts
                    .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_else(|| "no timestamp".into());
                out.push(ShellHistoryEntry {
                    shell: "fish".into(),
                    timestamp: ts,
                    display_time,
                    command: cmd,
                });
            }
        }
    }
    if let Some(prev) = current_cmd {
        out.push(ShellHistoryEntry {
            shell: "fish".into(),
            timestamp: None,
            display_time: "no timestamp".into(),
            command: prev,
        });
    }
    (out, has_ts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bash_and_zsh_timestamps() {
        let bash = "#1700000000\nls -la\n#1700000100\nflatpak list\n";
        let (b_entries, b_ts) = parse_bash_history(bash);
        assert!(b_ts);
        assert_eq!(b_entries.len(), 2);
        assert_eq!(b_entries[1].command, "flatpak list");

        let zsh = ": 1700000200:0;journalctl -p err\n";
        let (z_entries, z_ts) = parse_zsh_history(zsh);
        assert!(z_ts);
        assert_eq!(z_entries[0].command, "journalctl -p err");
    }
}
