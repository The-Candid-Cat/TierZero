use crate::backup::{restore_file_backups, FileBackupRecord};
use crate::config::AppConfig;
use crate::tools::{execute_shell_command, ActionExecutionResult};
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandLogEntry {
    pub id: i64,
    pub created_at: String,
    pub session_id: i64,
    /// "read_only" | "action" | "undo"
    pub kind: String,
    pub title: String,
    pub reason: String,
    pub command: String,
    /// "readonly" | "trivial_reversible" | "reversible" | "irreversible"
    pub reversibility: String,
    /// "none" | "trivial" | "moderate" | "severe" | "catastrophic"
    pub severity: String,
    pub undo_command: String,
    pub undo_hint: String,
    pub needs_admin: bool,
    pub exit_code: i32,
    pub output: String,
    /// "completed" | "active" | "undone" | "failed"
    pub status: String,
    pub undone_at: Option<String>,
    pub depends_on_id: Option<i64>,
    pub backups: Vec<FileBackupRecord>,
}

#[derive(Debug, Clone)]
pub struct NewCommandLog {
    pub session_id: i64,
    pub kind: String,
    pub title: String,
    pub reason: String,
    pub command: String,
    pub reversibility: String,
    pub severity: String,
    pub undo_command: String,
    pub undo_hint: String,
    pub needs_admin: bool,
    pub exit_code: i32,
    pub output: String,
    pub status: String,
    pub depends_on_id: Option<i64>,
    pub backups: Vec<FileBackupRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationSummary {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub title: String,
    pub message_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: i64,
    pub session_id: i64,
    pub created_at: String,
    pub role: String,
    pub text: String,
    pub reasoning: Option<String>,
    pub model_used: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UndoPlan {
    pub target: CommandLogEntry,
    /// Subsequent active actions that happened after `target` (ordered newest -> oldest)
    pub dependent_steps: Vec<CommandLogEntry>,
    /// Any steps in the cascade that have no automatic undo command or are irreversible
    pub irreversible_warnings: Vec<CommandLogEntry>,
}

#[derive(Debug, Clone)]
pub struct UndoRunReport {
    pub undone_ids: Vec<i64>,
    pub failed_step: Option<(i64, String)>,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct AuditStore {
    db_path: PathBuf,
}

impl AuditStore {
    pub fn open_default() -> Result<Self> {
        Self::open_in_dir(AppConfig::data_dir())
    }

    pub fn open_in_dir(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let db_path = dir.join("history.db");
        let store = Self { db_path };
        store.init_schema()?;
        Ok(store)
    }

    pub fn db_path(&self) -> &PathBuf {
        &self.db_path
    }

    fn connect(&self) -> Result<Connection> {
        Ok(Connection::open(&self.db_path)?)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.connect()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS command_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL,
                session_id INTEGER NOT NULL DEFAULT 0,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                reason TEXT NOT NULL,
                command TEXT NOT NULL,
                reversibility TEXT NOT NULL,
                severity TEXT NOT NULL,
                undo_command TEXT NOT NULL,
                undo_hint TEXT NOT NULL,
                needs_admin INTEGER NOT NULL DEFAULT 0,
                exit_code INTEGER NOT NULL DEFAULT 0,
                output TEXT NOT NULL,
                status TEXT NOT NULL,
                undone_at TEXT,
                depends_on_id INTEGER,
                backup_json TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS conversations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                title TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS conversation_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                role TEXT NOT NULL,
                text TEXT NOT NULL,
                reasoning TEXT,
                model_used TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_cmd_session ON command_logs(session_id);
            CREATE INDEX IF NOT EXISTS idx_cmd_kind_status ON command_logs(kind, status);
            CREATE INDEX IF NOT EXISTS idx_msg_session ON conversation_messages(session_id);",
        )?;
        // Seamless migration for existing v0.2 databases
        let _ = conn.execute(
            "ALTER TABLE command_logs ADD COLUMN backup_json TEXT NOT NULL DEFAULT ''",
            [],
        );
        Ok(())
    }

    pub fn log_command(&self, entry: NewCommandLog) -> Result<CommandLogEntry> {
        let conn = self.connect()?;
        let now = Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string();
        let backup_json = if entry.backups.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&entry.backups).unwrap_or_default()
        };
        conn.execute(
            "INSERT INTO command_logs (
                created_at, session_id, kind, title, reason, command,
                reversibility, severity, undo_command, undo_hint,
                needs_admin, exit_code, output, status, undone_at, depends_on_id, backup_json
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,NULL,?15,?16)",
            params![
                now,
                entry.session_id,
                entry.kind,
                entry.title,
                entry.reason,
                entry.command,
                entry.reversibility,
                entry.severity,
                entry.undo_command,
                entry.undo_hint,
                if entry.needs_admin { 1 } else { 0 },
                entry.exit_code,
                entry.output,
                entry.status,
                entry.depends_on_id,
                backup_json,
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(CommandLogEntry {
            id,
            created_at: now,
            session_id: entry.session_id,
            kind: entry.kind,
            title: entry.title,
            reason: entry.reason,
            command: entry.command,
            reversibility: entry.reversibility,
            severity: entry.severity,
            undo_command: entry.undo_command,
            undo_hint: entry.undo_hint,
            needs_admin: entry.needs_admin,
            exit_code: entry.exit_code,
            output: entry.output,
            status: entry.status,
            undone_at: None,
            depends_on_id: entry.depends_on_id,
            backups: entry.backups,
        })
    }

    pub fn list_commands(&self, limit: usize, filter: &str) -> Result<Vec<CommandLogEntry>> {
        let conn = self.connect()?;
        let q = filter.trim();
        let mut out = Vec::new();
        if q.is_empty() {
            let mut stmt = conn.prepare(
                "SELECT id, created_at, session_id, kind, title, reason, command,
                        reversibility, severity, undo_command, undo_hint,
                        needs_admin, exit_code, output, status, undone_at, depends_on_id, backup_json
                 FROM command_logs ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], map_command_row)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let like = format!("%{}%", q);
            let mut stmt = conn.prepare(
                "SELECT id, created_at, session_id, kind, title, reason, command,
                        reversibility, severity, undo_command, undo_hint,
                        needs_admin, exit_code, output, status, undone_at, depends_on_id, backup_json
                 FROM command_logs
                 WHERE title LIKE ?1 OR reason LIKE ?1 OR command LIKE ?1 OR output LIKE ?1 OR kind LIKE ?1
                 ORDER BY id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![like, limit as i64], map_command_row)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn get_command(&self, id: i64) -> Result<Option<CommandLogEntry>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, session_id, kind, title, reason, command,
                    reversibility, severity, undo_command, undo_hint,
                    needs_admin, exit_code, output, status, undone_at, depends_on_id, backup_json
             FROM command_logs WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![id], map_command_row)?;
        if let Some(row) = rows.next() {
            Ok(Some(row?))
        } else {
            Ok(None)
        }
    }

    /// Builds a cascade undo plan for ANY active state-changing step.
    /// Any newer active actions are listed newest -> oldest so the user gets a clear warning.
    pub fn plan_undo(&self, action_id: i64) -> Result<UndoPlan> {
        let target = self
            .get_command(action_id)?
            .ok_or_else(|| anyhow!("Action #{} not found in log.", action_id))?;

        if target.kind != "action" {
            return Err(anyhow!("Step #{} was read-only and made no changes to undo.", action_id));
        }
        if target.status == "undone" {
            return Err(anyhow!("Step #{} has already been undone.", action_id));
        }
        if target.status != "active" {
            return Err(anyhow!("Step #{} is not active (status: {}).", action_id, target.status));
        }

        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, session_id, kind, title, reason, command,
                    reversibility, severity, undo_command, undo_hint,
                    needs_admin, exit_code, output, status, undone_at, depends_on_id, backup_json
             FROM command_logs
             WHERE kind = 'action' AND status = 'active' AND id > ?1
             ORDER BY id DESC",
        )?;
        let rows = stmt.query_map(params![action_id], map_command_row)?;
        let mut dependent_steps = Vec::new();
        for r in rows {
            dependent_steps.push(r?);
        }

        let mut irreversible_warnings = Vec::new();
        for step in &dependent_steps {
            let has_backup = !step.backups.is_empty();
            if step.reversibility == "irreversible"
                || (step.undo_command.trim().is_empty() && !has_backup)
            {
                irreversible_warnings.push(step.clone());
            }
        }
        let target_has_backup = !target.backups.is_empty();
        if target.reversibility == "irreversible"
            || (target.undo_command.trim().is_empty() && !target_has_backup)
        {
            irreversible_warnings.push(target.clone());
        }

        Ok(UndoPlan {
            target,
            dependent_steps,
            irreversible_warnings,
        })
    }

    /// Executes an UndoPlan (either cascading through newer active steps newest->oldest, or only target).
    pub fn execute_undo_plan(
        &self,
        plan: &UndoPlan,
        cascade_dependents: bool,
    ) -> Result<UndoRunReport> {
        let mut steps_to_undo: Vec<CommandLogEntry> = Vec::new();
        if cascade_dependents {
            steps_to_undo.extend(plan.dependent_steps.clone());
        }
        steps_to_undo.push(plan.target.clone());

        let mut undone_ids = Vec::new();
        for step in steps_to_undo {
            let has_backups = !step.backups.is_empty();
            let has_cmd = !step.undo_command.trim().is_empty();
            if !has_backups && !has_cmd {
                return Ok(UndoRunReport {
                    undone_ids,
                    failed_step: Some((
                        step.id,
                        format!(
                            "Step #{} ({}) has no automatic undo command or file backup. Manual hint: {}",
                            step.id,
                            step.title,
                            if step.undo_hint.is_empty() {
                                "none"
                            } else {
                                &step.undo_hint
                            }
                        ),
                    )),
                    summary: format!("Stopped at step #{} (no automatic undo).", step.id),
                });
            }

            let mut log_notes = Vec::new();
            let mut overall_ok = true;
            let mut exit_code = 0i32;

            // 1. Restore any snapshotted config files losslessly first!
            if has_backups {
                match restore_file_backups(&step.backups) {
                    Ok(paths) => {
                        log_notes.push(format!("Restored backed-up file(s): {}", paths.join(", ")));
                    }
                    Err(e) => {
                        overall_ok = false;
                        exit_code = -1;
                        log_notes.push(format!("File backup restore failed: {}", e));
                    }
                }
            }

            // 2. Run undo_command if present (and file restore succeeded)
            if overall_ok && has_cmd {
                let res: ActionExecutionResult =
                    execute_shell_command(&step.undo_command, step.needs_admin, 30);
                exit_code = res.exit_code;
                if !res.output.trim().is_empty() {
                    log_notes.push(res.output);
                }
                if !res.success {
                    overall_ok = false;
                }
            }

            let combined_out = if log_notes.is_empty() {
                "(undone)".into()
            } else {
                log_notes.join("\n")
            };

            let _ = self.log_command(NewCommandLog {
                session_id: step.session_id,
                kind: "undo".into(),
                title: format!("Undo #{}: {}", step.id, step.title),
                reason: format!("User requested undo of step #{}", plan.target.id),
                command: if has_cmd {
                    step.undo_command.clone()
                } else {
                    "(restored file snapshot)".into()
                },
                reversibility: "readonly".into(),
                severity: "none".into(),
                undo_command: String::new(),
                undo_hint: String::new(),
                needs_admin: step.needs_admin,
                exit_code,
                output: combined_out.clone(),
                status: if overall_ok {
                    "completed".into()
                } else {
                    "failed".into()
                },
                depends_on_id: Some(step.id),
                backups: Vec::new(),
            });

            if overall_ok {
                self.mark_undone(step.id)?;
                undone_ids.push(step.id);
            } else {
                return Ok(UndoRunReport {
                    undone_ids,
                    failed_step: Some((
                        step.id,
                        format!(
                            "Undo of #{} ({}) failed (exit {}): {}",
                            step.id, step.title, exit_code, combined_out
                        ),
                    )),
                    summary: format!("Undo failed at step #{}; remaining steps were not run.", step.id),
                });
            }
        }

        let summary = if undone_ids.len() == 1 {
            format!("Undid step #{} ({}).", plan.target.id, plan.target.title)
        } else {
            format!(
                "Undid {} steps in reverse order back through #{} ({}).",
                undone_ids.len(),
                plan.target.id,
                plan.target.title
            )
        };

        Ok(UndoRunReport {
            undone_ids,
            failed_step: None,
            summary,
        })
    }

    pub fn mark_undone(&self, id: i64) -> Result<()> {
        let conn = self.connect()?;
        let now = Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string();
        conn.execute(
            "UPDATE command_logs SET status = 'undone', undone_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        Ok(())
    }

    /// Compact prompt summary of recent commands & active actions so the AI ALWAYS knows what TierZero already did.
    pub fn recent_actions_prompt_context(&self, limit: usize) -> String {
        match self.list_commands(limit, "") {
            Ok(items) if !items.is_empty() => {
                let mut out = String::new();
                for c in items.into_iter().rev() {
                    let cmd_short: String = c.command.trim().chars().take(120).collect();
                    let cmd_ellipsis = if c.command.trim().chars().count() > 120 {
                        "…"
                    } else {
                        ""
                    };
                    if c.reason.trim().is_empty() || c.reason.trim() == c.title.trim() {
                        out.push_str(&format!(
                            "- [#{} | {} | {} | {}] {} — `{}{}`\n",
                            c.id, c.created_at, c.kind, c.status, c.title, cmd_short, cmd_ellipsis
                        ));
                    } else {
                        let reason_short: String = c.reason.trim().chars().take(90).collect();
                        out.push_str(&format!(
                            "- [#{} | {} | {} | {}] {} — `{}{}` ({})\n",
                            c.id,
                            c.created_at,
                            c.kind,
                            c.status,
                            c.title,
                            cmd_short,
                            cmd_ellipsis,
                            reason_short
                        ));
                    }
                }
                out
            }
            _ => "No commands have been run by TierZero yet.\n".to_string(),
        }
    }

    /// Compact prompt summary of commands/outputs already executed during a specific conversation
    /// so resuming a previous chat never wastes time re-running the same checks.
    pub fn session_commands_prompt_context(&self, session_id: i64, limit: usize) -> String {
        let Ok(conn) = self.connect() else {
            return String::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, created_at, session_id, kind, title, reason, command,
                    reversibility, severity, undo_command, undo_hint,
                    needs_admin, exit_code, output, status, undone_at, depends_on_id, backup_json
             FROM command_logs WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2",
        ) else {
            return String::new();
        };
        let Ok(rows) = stmt.query_map(params![session_id, limit as i64], map_command_row) else {
            return String::new();
        };
        let mut items: Vec<CommandLogEntry> = rows.flatten().collect();
        if items.is_empty() {
            return String::new();
        }
        items.reverse();
        let mut out = String::from("\n## 6. COMMAND OUTPUTS ALREADY RUN IN THIS CHAT\n");
        for c in items {
            let trimmed_out: String = c.output.trim().chars().take(900).collect();
            out.push_str(&format!(
                "- `{}` (exit {}):\n{}\n",
                c.command, c.exit_code, trimmed_out
            ));
        }
        out
    }

    // --- High-level Conversation Log ---

    pub fn create_conversation(&self, first_user_prompt: &str) -> Result<i64> {
        let conn = self.connect()?;
        let now = Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
        let title: String = first_user_prompt
            .lines()
            .next()
            .unwrap_or("New conversation")
            .trim()
            .chars()
            .take(64)
            .collect();
        let title = if title.is_empty() {
            "Conversation".into()
        } else {
            title
        };
        conn.execute(
            "INSERT INTO conversations (created_at, updated_at, title) VALUES (?1, ?2, ?3)",
            params![now, now, title],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn append_message(
        &self,
        session_id: i64,
        role: &str,
        text: &str,
        reasoning: Option<&str>,
        model_used: Option<&str>,
    ) -> Result<()> {
        let conn = self.connect()?;
        let now = Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string();
        conn.execute(
            "INSERT INTO conversation_messages (session_id, created_at, role, text, reasoning, model_used)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, now, role, text, reasoning, model_used],
        )?;
        conn.execute(
            "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        Ok(())
    }

    pub fn list_conversations(&self, limit: usize) -> Result<Vec<ConversationSummary>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT c.id, c.created_at, c.updated_at, c.title,
                    (SELECT COUNT(*) FROM conversation_messages m WHERE m.session_id = c.id)
             FROM conversations c
             ORDER BY c.id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(ConversationSummary {
                id: r.get(0)?,
                created_at: r.get(1)?,
                updated_at: r.get(2)?,
                title: r.get(3)?,
                message_count: r.get::<_, i64>(4)? as usize,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn load_conversation_messages(&self, session_id: i64) -> Result<Vec<StoredMessage>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, created_at, role, text, reasoning, model_used
             FROM conversation_messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(StoredMessage {
                id: r.get(0)?,
                session_id: r.get(1)?,
                created_at: r.get(2)?,
                role: r.get(3)?,
                text: r.get(4)?,
                reasoning: r.get(5)?,
                model_used: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn delete_conversation(&self, session_id: i64) -> Result<()> {
        let conn = self.connect()?;
        conn.execute(
            "DELETE FROM conversation_messages WHERE session_id = ?1",
            params![session_id],
        )?;
        conn.execute(
            "DELETE FROM conversations WHERE id = ?1",
            params![session_id],
        )?;
        Ok(())
    }
}

fn map_command_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CommandLogEntry> {
    let backup_str: String = r.get(17).unwrap_or_default();
    let backups: Vec<FileBackupRecord> = if backup_str.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&backup_str).unwrap_or_default()
    };
    Ok(CommandLogEntry {
        id: r.get(0)?,
        created_at: r.get(1)?,
        session_id: r.get(2)?,
        kind: r.get(3)?,
        title: r.get(4)?,
        reason: r.get(5)?,
        command: r.get(6)?,
        reversibility: r.get(7)?,
        severity: r.get(8)?,
        undo_command: r.get(9)?,
        undo_hint: r.get(10)?,
        needs_admin: r.get::<_, i64>(11)? != 0,
        exit_code: r.get(12)?,
        output: r.get(13)?,
        status: r.get(14)?,
        undone_at: r.get(15)?,
        depends_on_id: r.get(16)?,
        backups,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascade_undo_plans_and_reverses_in_order() {
        let dir = std::env::temp_dir().join(format!("tierzero-audit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AuditStore::open_in_dir(dir.clone()).unwrap();

        let step1 = store
            .log_command(NewCommandLog {
                session_id: 1,
                kind: "action".into(),
                title: "Step 1".into(),
                reason: "Initial change".into(),
                command: "echo step1".into(),
                reversibility: "reversible".into(),
                severity: "trivial".into(),
                undo_command: "echo undo1".into(),
                undo_hint: "Undo step 1".into(),
                needs_admin: false,
                exit_code: 0,
                output: "step1".into(),
                status: "active".into(),
                depends_on_id: None,
                backups: Vec::new(),
            })
            .unwrap();

        let step2 = store
            .log_command(NewCommandLog {
                session_id: 1,
                kind: "action".into(),
                title: "Step 2".into(),
                reason: "Follow-up change".into(),
                command: "echo step2".into(),
                reversibility: "reversible".into(),
                severity: "trivial".into(),
                undo_command: "echo undo2".into(),
                undo_hint: "Undo step 2".into(),
                needs_admin: false,
                exit_code: 0,
                output: "step2".into(),
                status: "active".into(),
                depends_on_id: Some(step1.id),
                backups: Vec::new(),
            })
            .unwrap();

        let plan = store.plan_undo(step1.id).unwrap();
        assert_eq!(plan.dependent_steps.len(), 1);
        assert_eq!(plan.dependent_steps[0].id, step2.id);

        let report = store.execute_undo_plan(&plan, true).unwrap();
        assert!(report.failed_step.is_none());
        assert_eq!(report.undone_ids, vec![step2.id, step1.id]);

        // Re-undoing step1 must now be rejected
        assert!(store.plan_undo(step1.id).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
