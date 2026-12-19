pub mod claude;
pub mod config;
pub mod memory;
pub mod profile;
pub mod redact;
pub mod tools;

pub use claude::{
    AgentResponse, ChatMessage, ChatRole, ClaudeEngine, CostTracker, PendingAction, ToolTrace,
};
pub use config::{AppConfig, ModelMode};
pub use memory::{MemoryEntry, MemoryStore};
pub use profile::MachineProfile;
pub use redact::redact_secrets;
pub use tools::{
    execute_approved_action, open_path_in_file_manager, read_clipboard_text, FileMatch,
    HealthPulse, ProposedAction,
};
