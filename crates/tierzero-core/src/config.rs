use anyhow::Result;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_CLAUDE_MODEL: &str = "claude-sonnet-4-6";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4.1";
pub const DEFAULT_OPENROUTER_MODEL: &str = "anthropic/claude-sonnet-4.6";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    Anthropic,
    Gemini,
    OpenAi,
    OpenRouter,
    LocalOpenAi,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Claude",
            Self::Gemini => "Gemini",
            Self::OpenAi => "OpenAI",
            Self::OpenRouter => "OpenRouter",
            Self::LocalOpenAi => "Local AI",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub provider: ProviderKind,
    pub api_key: String,
    /// For LocalOpenAi: "default" auto-discovers Ollama/LM Studio/llama.cpp, or custom URL.
    pub base_url: String,
    pub model_name: String,
}

impl ModelEntry {
    pub fn is_local(&self) -> bool {
        self.provider == ProviderKind::LocalOpenAi
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelRouting {
    /// 1. Running read-only checks & quick lookups
    pub readonly_model_id: String,
    /// 2. Reasoning about the problem & reversible fixes
    pub reasoning_model_id: String,
    /// 3. Second-opinion safety review before irreversible / severe actions
    pub irreversible_review_model_id: String,
    /// 4. Post-task context & Machine Memory summary
    pub summary_model_id: String,
    /// If the chosen model is offline or fails, try another saved model automatically
    pub auto_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingRole {
    ReadOnly,
    ReasoningAndFixes,
    IrreversibleReview,
    Summary,
}

/// Auto-detects provider and sensible default model from an API key prefix.
pub fn detect_provider_from_key(key: &str) -> (ProviderKind, &'static str) {
    let k = key.trim();
    if k.starts_with("sk-ant-") {
        (ProviderKind::Anthropic, DEFAULT_CLAUDE_MODEL)
    } else if k.starts_with("AIza") || k.starts_with("AQ.") {
        (ProviderKind::Gemini, DEFAULT_GEMINI_MODEL)
    } else if k.starts_with("sk-or-") {
        (ProviderKind::OpenRouter, DEFAULT_OPENROUTER_MODEL)
    } else {
        (ProviderKind::OpenAi, DEFAULT_OPENAI_MODEL)
    }
}

pub fn default_model_for_provider(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Anthropic => DEFAULT_CLAUDE_MODEL,
        ProviderKind::Gemini => DEFAULT_GEMINI_MODEL,
        ProviderKind::OpenRouter => DEFAULT_OPENROUTER_MODEL,
        ProviderKind::OpenAi => DEFAULT_OPENAI_MODEL,
        ProviderKind::LocalOpenAi => "",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Legacy single-key field kept for automatic migration into `models`
    pub anthropic_api_key: String,
    pub models: Vec<ModelEntry>,
    pub routing: ModelRouting,
    pub team_cheat_sheet: String,
    pub always_on_top: bool,
    pub redaction_enabled: bool,
    pub technical_mode: bool,
    pub extended_thinking: bool,
    pub auto_run_reversible: bool,
    pub shell_history_days: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut models = Vec::new();
        if let Ok(env_key) = std::env::var("ANTHROPIC_API_KEY") {
            if !env_key.trim().is_empty() {
                models.push(ModelEntry {
                    id: "claude_env".into(),
                    name: "Claude (Env)".into(),
                    provider: ProviderKind::Anthropic,
                    api_key: env_key,
                    base_url: String::new(),
                    model_name: DEFAULT_CLAUDE_MODEL.into(),
                });
            }
        }
        Self {
            anthropic_api_key: String::new(),
            models,
            routing: ModelRouting {
                auto_fallback: true,
                ..Default::default()
            },
            team_cheat_sheet: String::new(),
            always_on_top: true,
            redaction_enabled: true,
            technical_mode: false,
            extended_thinking: true,
            auto_run_reversible: false,
            shell_history_days: 7,
        }
    }
}

impl AppConfig {
    pub fn data_dir() -> PathBuf {
        let dir = if let Some(proj) = ProjectDirs::from("ai", "tierzero", "TierZero") {
            proj.config_dir().to_path_buf()
        } else {
            dirs_home().join(".tierzero")
        };
        let _ = fs::create_dir_all(&dir);

        // One-time seamless migration from legacy `IT-gAI` config directory if present
        if !dir.join("config.json").exists() {
            if let Some(legacy_proj) = ProjectDirs::from("ai", "itgai", "IT-gAI") {
                let legacy_dir = legacy_proj.config_dir();
                if legacy_dir.exists() && legacy_dir != dir {
                    for fname in ["config.json", "memory.db", "memory.md", "history.db", "profile.json"] {
                        let src = legacy_dir.join(fname);
                        let dst = dir.join(fname);
                        if src.exists() && !dst.exists() {
                            let _ = fs::copy(&src, &dst);
                        }
                    }
                }
            }
        }
        dir
    }

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                // Migrate legacy single Anthropic key if present
                if cfg.models.is_empty() && !cfg.anthropic_api_key.trim().is_empty() {
                    let key = std::mem::take(&mut cfg.anthropic_api_key);
                    cfg.models.push(ModelEntry {
                        id: "claude_1".into(),
                        name: "Claude".into(),
                        provider: ProviderKind::Anthropic,
                        api_key: key,
                        base_url: String::new(),
                        model_name: DEFAULT_CLAUDE_MODEL.into(),
                    });
                    let _ = cfg.save();
                }
                // Upgrade deprecated gemini-2.5-flash entries automatically
                let mut migrated = false;
                for m in &mut cfg.models {
                    if m.provider == ProviderKind::Gemini && m.model_name == "gemini-2.5-flash" {
                        m.model_name = DEFAULT_GEMINI_MODEL.into();
                        migrated = true;
                    }
                }
                if migrated {
                    let _ = cfg.save();
                }
                if cfg.shell_history_days == 0 {
                    cfg.shell_history_days = 7;
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn has_any_model(&self) -> bool {
        !self.models.is_empty()
    }

    pub fn next_model_id(&self) -> String {
        let mut n = self.models.len() + 1;
        loop {
            let candidate = format!("model_{}", n);
            if !self.models.iter().any(|m| m.id == candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    /// Resolves the configured model for a given role, falling back gracefully to the primary model.
    pub fn resolve_model(&self, role: RoutingRole) -> Option<&ModelEntry> {
        if self.models.is_empty() {
            return None;
        }
        let target_id = match role {
            RoutingRole::ReadOnly => &self.routing.readonly_model_id,
            RoutingRole::ReasoningAndFixes => &self.routing.reasoning_model_id,
            RoutingRole::IrreversibleReview => {
                if !self.routing.irreversible_review_model_id.is_empty() {
                    &self.routing.irreversible_review_model_id
                } else {
                    &self.routing.reasoning_model_id
                }
            }
            RoutingRole::Summary => {
                if !self.routing.summary_model_id.is_empty() {
                    &self.routing.summary_model_id
                } else {
                    &self.routing.readonly_model_id
                }
            }
        };
        if !target_id.is_empty() {
            if let Some(m) = self.models.iter().find(|m| &m.id == target_id) {
                return Some(m);
            }
        }
        self.models.first()
    }

    pub fn remove_model(&mut self, id: &str) {
        self.models.retain(|m| m.id != id);
        if self.routing.readonly_model_id == id {
            self.routing.readonly_model_id.clear();
        }
        if self.routing.reasoning_model_id == id {
            self.routing.reasoning_model_id.clear();
        }
        if self.routing.irreversible_review_model_id == id {
            self.routing.irreversible_review_model_id.clear();
        }
        if self.routing.summary_model_id == id {
            self.routing.summary_model_id.clear();
        }
    }
}

pub fn dirs_home() -> PathBuf {
    directories::UserDirs::new()
        .map(|u| u.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_providers_from_api_key_prefixes() {
        assert_eq!(detect_provider_from_key("sk-ant-api03-abc").0, ProviderKind::Anthropic);
        assert_eq!(detect_provider_from_key("AIzaSyAbc123").0, ProviderKind::Gemini);
        assert_eq!(detect_provider_from_key("AQ.Ab8RN6xyz123").0, ProviderKind::Gemini);
        assert_eq!(detect_provider_from_key("sk-or-v1-abc").0, ProviderKind::OpenRouter);
        assert_eq!(detect_provider_from_key("sk-proj-abc").0, ProviderKind::OpenAi);
    }
}
