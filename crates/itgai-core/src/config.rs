use anyhow::Result;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_FAST_MODEL: &str = "claude-haiku-4-5";
pub const DEFAULT_DEEP_MODEL: &str = "claude-sonnet-4-6";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelMode {
    Auto,
    Fast,
    Deep,
}

impl Default for ModelMode {
    fn default() -> Self {
        Self::Auto
    }
}

impl ModelMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Smart routing)",
            Self::Fast => "Fast (Claude Haiku 4.5)",
            Self::Deep => "Deep (Claude Sonnet 4.6)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub anthropic_api_key: String,
    pub model_mode: ModelMode,
    pub fast_model: String,
    pub deep_model: String,
    pub team_cheat_sheet: String,
    pub always_on_top: bool,
    pub redaction_enabled: bool,
    /// False = Plain English (default), True = Technical language default
    pub technical_mode: bool,
    /// Enables Claude Extended Thinking before concluding
    pub extended_thinking: bool,
    /// When true, trivial reversible actions auto-run and log with 1-click Undo;
    /// irreversible actions ALWAYS require explicit approval.
    pub auto_run_trivial_reversible: bool,
    /// Default lookback days for Your Terminal History
    pub shell_history_days: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            anthropic_api_key: std::env::var("ANTHROPIC_API_KEY").unwrap_or_default(),
            model_mode: ModelMode::Auto,
            fast_model: DEFAULT_FAST_MODEL.to_string(),
            deep_model: DEFAULT_DEEP_MODEL.to_string(),
            team_cheat_sheet: String::new(),
            always_on_top: true,
            redaction_enabled: true,
            technical_mode: false,
            extended_thinking: true,
            auto_run_trivial_reversible: false,
            shell_history_days: 7,
        }
    }
}

impl AppConfig {
    pub fn data_dir() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("ai", "itgai", "IT-gAI") {
            let dir = proj.config_dir().to_path_buf();
            let _ = fs::create_dir_all(&dir);
            return dir;
        }
        let fallback = dirs_home().join(".itgai");
        let _ = fs::create_dir_all(&fallback);
        fallback
    }

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                if cfg.anthropic_api_key.trim().is_empty() {
                    if let Ok(env_key) = std::env::var("ANTHROPIC_API_KEY") {
                        cfg.anthropic_api_key = env_key;
                    }
                }
                if cfg.fast_model.trim().is_empty() {
                    cfg.fast_model = DEFAULT_FAST_MODEL.to_string();
                }
                if cfg.deep_model.trim().is_empty() {
                    cfg.deep_model = DEFAULT_DEEP_MODEL.to_string();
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

    pub fn has_api_key(&self) -> bool {
        !self.anthropic_api_key.trim().is_empty()
    }
}

pub fn dirs_home() -> PathBuf {
    directories::UserDirs::new()
        .map(|u| u.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}
