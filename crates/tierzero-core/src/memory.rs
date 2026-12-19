use crate::config::AppConfig;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: i64,
    pub created_at: String,
    pub category: String,
    pub title: String,
    pub symptom: String,
    pub root_cause: String,
    pub solution: String,
    pub revert_hint: String,
    pub tags: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMemoryEntry {
    pub category: String,
    pub title: String,
    pub symptom: String,
    pub root_cause: String,
    pub solution: String,
    pub revert_hint: String,
    pub tags: String,
}

#[derive(Debug, Clone)]
pub struct MemoryStore {
    db_path: PathBuf,
    markdown_path: PathBuf,
}

impl MemoryStore {
    pub fn open_default() -> Result<Self> {
        let dir = AppConfig::data_dir();
        Self::open_in_dir(dir)
    }

    pub fn open_in_dir(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let db_path = dir.join("memory.db");
        let markdown_path = dir.join("memory.md");
        let store = Self {
            db_path,
            markdown_path,
        };
        store.init_schema()?;
        store.sync_markdown()?;
        Ok(store)
    }

    pub fn markdown_path(&self) -> &PathBuf {
        &self.markdown_path
    }

    fn connect(&self) -> Result<Connection> {
        Ok(Connection::open(&self.db_path)?)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.connect()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                symptom TEXT NOT NULL,
                root_cause TEXT NOT NULL,
                solution TEXT NOT NULL,
                revert_hint TEXT NOT NULL,
                tags TEXT NOT NULL
            );",
        )?;
        Ok(())
    }

    pub fn add(&self, entry: NewMemoryEntry) -> Result<MemoryEntry> {
        let conn = self.connect()?;
        let now = Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
        let category = if entry.category.trim().is_empty() {
            "fix".to_string()
        } else {
            entry.category.trim().to_lowercase()
        };
        let title_clean = entry.title.trim();

        // Deduplicate if an identical title was already saved recently
        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM memories WHERE lower(title) = lower(?1) ORDER BY id DESC LIMIT 1",
                params![title_clean],
                |r| r.get(0),
            )
            .ok();
        if let Some(eid) = existing_id {
            conn.execute(
                "UPDATE memories SET created_at=?1, category=?2, symptom=?3, root_cause=?4, solution=?5, revert_hint=?6, tags=?7 WHERE id=?8",
                params![
                    now,
                    category,
                    entry.symptom.trim(),
                    entry.root_cause.trim(),
                    entry.solution.trim(),
                    entry.revert_hint.trim(),
                    entry.tags.trim(),
                    eid,
                ],
            )?;
            let _ = self.sync_markdown();
            return Ok(MemoryEntry {
                id: eid,
                created_at: now,
                category,
                title: title_clean.to_string(),
                symptom: entry.symptom.trim().to_string(),
                root_cause: entry.root_cause.trim().to_string(),
                solution: entry.solution.trim().to_string(),
                revert_hint: entry.revert_hint.trim().to_string(),
                tags: entry.tags.trim().to_string(),
            });
        }

        conn.execute(
            "INSERT INTO memories (created_at, category, title, symptom, root_cause, solution, revert_hint, tags)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                now,
                category,
                title_clean,
                entry.symptom.trim(),
                entry.root_cause.trim(),
                entry.solution.trim(),
                entry.revert_hint.trim(),
                entry.tags.trim(),
            ],
        )?;
        let id = conn.last_insert_rowid();
        let saved = MemoryEntry {
            id,
            created_at: now,
            category,
            title: entry.title.trim().to_string(),
            symptom: entry.symptom.trim().to_string(),
            root_cause: entry.root_cause.trim().to_string(),
            solution: entry.solution.trim().to_string(),
            revert_hint: entry.revert_hint.trim().to_string(),
            tags: entry.tags.trim().to_string(),
        };
        let _ = self.sync_markdown();
        Ok(saved)
    }

    pub fn list(&self, limit: usize) -> Result<Vec<MemoryEntry>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, category, title, symptom, root_cause, solution, revert_hint, tags
             FROM memories ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(MemoryEntry {
                id: r.get(0)?,
                created_at: r.get(1)?,
                category: r.get(2)?,
                title: r.get(3)?,
                symptom: r.get(4)?,
                root_cause: r.get(5)?,
                solution: r.get(6)?,
                revert_hint: r.get(7)?,
                tags: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MemoryEntry>> {
        let q = query.trim();
        if q.is_empty() {
            return self.list(limit);
        }
        let like = format!("%{}%", q);
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, category, title, symptom, root_cause, solution, revert_hint, tags
             FROM memories
             WHERE title LIKE ?1 OR symptom LIKE ?1 OR root_cause LIKE ?1 OR solution LIKE ?1 OR tags LIKE ?1 OR category LIKE ?1
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![like, limit as i64], |r| {
            Ok(MemoryEntry {
                id: r.get(0)?,
                created_at: r.get(1)?,
                category: r.get(2)?,
                title: r.get(3)?,
                symptom: r.get(4)?,
                root_cause: r.get(5)?,
                solution: r.get(6)?,
                revert_hint: r.get(7)?,
                tags: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        let conn = self.connect()?;
        conn.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
        let _ = self.sync_markdown();
        Ok(())
    }

    pub fn sync_markdown(&self) -> Result<()> {
        let items = self.list(200)?;
        let mut md = String::from(
            "# TierZero — Machine Memory Ledger\n\n\
             This file is automatically synced from your local Fix & Workaround database.\n\
             TierZero reads this memory so it never forgets settings, workarounds, or past fixes on your device.\n\n",
        );
        if items.is_empty() {
            md.push_str("_No saved fixes or device notes yet._\n");
        } else {
            for e in items {
                md.push_str(&format!(
                    "## [#{}] {} (`{}` · {})\n",
                    e.id, e.title, e.category, e.created_at
                ));
                if !e.symptom.is_empty() {
                    md.push_str(&format!("- **Symptom:** {}\n", e.symptom));
                }
                if !e.root_cause.is_empty() {
                    md.push_str(&format!("- **Root cause:** {}\n", e.root_cause));
                }
                if !e.solution.is_empty() {
                    md.push_str(&format!("- **Fix / Setting applied:** {}\n", e.solution));
                }
                if !e.revert_hint.is_empty() {
                    md.push_str(&format!("- **How to undo:** {}\n", e.revert_hint));
                }
                if !e.tags.is_empty() {
                    md.push_str(&format!("- **Tags:** {}\n", e.tags));
                }
                md.push('\n');
            }
        }
        fs::write(&self.markdown_path, md)?;
        Ok(())
    }

    /// Formats recent machine memories for injection into Claude's cached context.
    pub fn to_prompt_context(&self, limit: usize) -> String {
        match self.list(limit) {
            Ok(items) if !items.is_empty() => {
                let mut out = String::new();
                for e in items {
                    out.push_str(&format!(
                        "- [{} | {}] {} — Symptom: {} | Cause: {} | Fix: {} | Undo: {}\n",
                        e.created_at,
                        e.category,
                        e.title,
                        if e.symptom.is_empty() { "-" } else { &e.symptom },
                        if e.root_cause.is_empty() {
                            "-"
                        } else {
                            &e.root_cause
                        },
                        if e.solution.is_empty() {
                            "-"
                        } else {
                            &e.solution
                        },
                        if e.revert_hint.is_empty() {
                            "-"
                        } else {
                            &e.revert_hint
                        },
                    ));
                }
                out
            }
            _ => "No past fixes or custom workarounds recorded on this machine yet.\n".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_crud_and_markdown_sync() {
        let dir = std::env::temp_dir().join(format!("tierzero-mem-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = MemoryStore::open_in_dir(dir.clone()).unwrap();
        let added = store
            .add(NewMemoryEntry {
                category: "workaround".into(),
                title: "USB Mic drops after suspend".into(),
                symptom: "Mic disappears after sleep".into(),
                root_cause: "WirePlumber autosuspend".into(),
                solution: "Restarted wireplumber user service".into(),
                revert_hint: "systemctl --user restart wireplumber".into(),
                tags: "audio,mic,pipewire".into(),
            })
            .unwrap();
        assert_eq!(store.list(10).unwrap().len(), 1);
        assert_eq!(store.search("WirePlumber", 10).unwrap().len(), 1);
        let md = fs::read_to_string(store.markdown_path()).unwrap();
        assert!(md.contains("USB Mic drops after suspend"));
        store.delete(added.id).unwrap();
        assert!(store.list(10).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
