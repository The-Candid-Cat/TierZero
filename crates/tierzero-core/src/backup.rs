use crate::config::{dirs_home, AppConfig};
use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_BACKUP_FILE_BYTES: u64 = 10 * 1024 * 1024; // 10 MB safety cap

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileBackupRecord {
    pub original_path: String,
    pub backup_path: String,
}

/// Scans a shell command for existing regular files referenced in it, copies them into
/// `~/.config/tierzero/backups/`, and returns the backup manifest so Undo can restore exact bytes.
pub fn snapshot_files_in_command(command: &str) -> Vec<FileBackupRecord> {
    let root = AppConfig::data_dir().join("backups");
    snapshot_files_in_command_to_dir(command, &root)
}

pub fn snapshot_files_in_command_to_dir(command: &str, backup_root: &Path) -> Vec<FileBackupRecord> {
    let candidates = extract_existing_file_paths(command);
    if candidates.is_empty() {
        return Vec::new();
    }

    let stamp = Utc::now().format("%Y%m%d_%H%M%S_%3f").to_string();
    let dir = backup_root.join(stamp);
    if fs::create_dir_all(&dir).is_err() {
        return Vec::new();
    }

    let mut records = Vec::new();
    for (idx, orig) in candidates.into_iter().enumerate() {
        let Ok(meta) = fs::metadata(&orig) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_BACKUP_FILE_BYTES {
            continue;
        }
        let fname = orig
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        let dest = dir.join(format!("{}_{}", idx, fname));
        if fs::copy(&orig, &dest).is_ok() {
            records.push(FileBackupRecord {
                original_path: orig.to_string_lossy().to_string(),
                backup_path: dest.to_string_lossy().to_string(),
            });
        }
    }
    records
}

/// Restores all backed-up files from a backup manifest back to their original paths.
pub fn restore_file_backups(records: &[FileBackupRecord]) -> Result<Vec<String>> {
    let mut restored = Vec::new();
    for rec in records {
        let src = Path::new(&rec.backup_path);
        let dst = Path::new(&rec.original_path);
        if !src.exists() {
            anyhow::bail!("Backup snapshot missing: {}", rec.backup_path);
        }
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::copy(src, dst)?;
        restored.push(rec.original_path.clone());
    }
    Ok(restored)
}

fn extract_existing_file_paths(command: &str) -> Vec<PathBuf> {
    let home = dirs_home();
    let home_str = home.to_string_lossy().to_string();
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    // Split command into shell-ish tokens, trimming surrounding quotes/punctuation
    for raw_tok in command.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| {
            matches!(c, '\'' | '"' | ';' | ',' | ')' | '(' | '>' | '<' | '|')
        });
        if tok.is_empty() || tok.starts_with('-') {
            continue;
        }
        // Handle key=path flags like `--file=/path/to/foo`
        let path_part = if let Some((_, rhs)) = tok.split_once('=') {
            rhs.trim_matches(|c: char| matches!(c, '\'' | '"'))
        } else {
            tok
        };

        let expanded = if let Some(rest) = path_part.strip_prefix("~/") {
            home.join(rest)
        } else if let Some(rest) = path_part.strip_prefix("$HOME/") {
            home.join(rest)
        } else if let Some(rest) = path_part.strip_prefix("${HOME}/") {
            home.join(rest)
        } else if path_part.starts_with('/')
            || (path_part.len() > 3 && path_part.as_bytes()[1] == b':')
        {
            PathBuf::from(path_part)
        } else {
            continue;
        };

        // Ignore binaries in /usr/bin, /bin, /sbin, /dev/null
        let s = expanded.to_string_lossy().to_string();
        if s.starts_with("/usr/bin/")
            || s.starts_with("/bin/")
            || s.starts_with("/sbin/")
            || s.starts_with("/dev/")
            || s.starts_with("/proc/")
            || s.starts_with("/sys/")
        {
            continue;
        }
        // Only snapshot user files, writable config files, or OS temp files (Linux /tmp, macOS /var/folders, Windows %TEMP%)
        let temp_str = std::env::temp_dir().to_string_lossy().to_string();
        let is_user_or_cfg = s.starts_with(&home_str)
            || s.starts_with(&temp_str)
            || s.starts_with("/etc/")
            || s.starts_with("/tmp/");
        if !is_user_or_cfg {
            continue;
        }

        if expanded.is_file() && seen.insert(s) {
            out.push(expanded);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_and_restores_modified_file() {
        let base_tmp = std::env::temp_dir().join(format!("tierzero-bak-suite-{}", std::process::id()));
        let backup_root = base_tmp.join("backups");
        let _ = fs::create_dir_all(&base_tmp);
        let tmp = base_tmp.join("sample.conf");
        fs::write(&tmp, "original=true\n").unwrap();

        let cmd = format!("sed -i 's/true/false/' {}", tmp.display());
        let backups = snapshot_files_in_command_to_dir(&cmd, &backup_root);
        assert_eq!(backups.len(), 1);

        // Simulate edit
        fs::write(&tmp, "original=false\n").unwrap();
        assert_eq!(fs::read_to_string(&tmp).unwrap(), "original=false\n");

        // Restore via snapshot
        let restored = restore_file_backups(&backups).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(fs::read_to_string(&tmp).unwrap(), "original=true\n");

        let _ = fs::remove_dir_all(&base_tmp);
    }
}
