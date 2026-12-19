pub mod audit;
pub mod claude;
pub mod config;
pub mod memory;
pub mod profile;
pub mod redact;
pub mod shell_history;
pub mod tools;

pub use audit::{
    AuditStore, CommandLogEntry, ConversationSummary, NewCommandLog, StoredMessage, UndoPlan,
    UndoRunReport,
};
pub use claude::{
    AgentResponse, ChatMessage, ChatRole, ClaudeEngine, CostTracker, PendingAction, ToolTrace,
};
pub use config::{AppConfig, ModelMode};
pub use memory::{MemoryEntry, MemoryStore};
pub use profile::MachineProfile;
pub use redact::redact_secrets;
pub use shell_history::{load_shell_history, ShellHistoryEntry, ShellHistoryReport};
pub use tools::{
    execute_approved_action, open_path_in_file_manager, read_clipboard_text,
    run_readonly_terminal_command, validate_readonly_command, FileMatch, HealthPulse,
    ProposedAction,
};
