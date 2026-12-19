pub mod audit;
pub mod backup;
pub mod claude;
pub mod config;
pub mod local_models;
pub mod memory;
pub mod profile;
pub mod providers;
pub mod redact;
pub mod shell_history;
pub mod tools;
pub mod xray;

pub use audit::{
    AuditStore, CommandLogEntry, ConversationSummary, NewCommandLog, StoredMessage, UndoPlan,
    UndoRunReport,
};
pub use backup::{restore_file_backups, snapshot_files_in_command, FileBackupRecord};
pub use claude::{
    build_initial_context_snapshot, AgentResponse, ChatMessage, ChatRole, ClaudeEngine,
    CostTracker, PendingAction, ToolTrace,
};
pub use config::{
    default_model_for_provider, detect_provider_from_key, AppConfig, ModelEntry, ModelRouting,
    ProviderKind, RoutingRole,
};
pub use local_models::{discover_local_models, fetch_provider_models, LocalDiscoveryResult};
pub use memory::{MemoryEntry, MemoryStore};
pub use profile::MachineProfile;
pub use providers::{summarize_chat_for_memory, translate_reply_mode_async_helper};
pub use redact::redact_secrets;
pub use shell_history::{load_shell_history, ShellHistoryEntry, ShellHistoryReport};
pub use tools::{
    execute_approved_action, open_path_in_file_manager, read_clipboard_text,
    run_readonly_terminal_command, validate_readonly_command, FileMatch, HealthPulse,
    ProposedAction,
};
pub use xray::{run_machine_xray, MachineXRay, XRayFinding};
