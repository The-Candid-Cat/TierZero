use crate::theme;
use egui::{
    text::LayoutJob, Color32, CornerRadius, FontFamily, FontId, Margin, RichText, ScrollArea,
    Stroke, TextFormat, Vec2, ViewportCommand,
};
use tierzero_core::memory::NewMemoryEntry;
use tierzero_core::{
    build_initial_context_snapshot, default_model_for_provider, detect_provider_from_key,
    discover_local_models, execute_approved_action, fetch_provider_models, load_shell_history,
    open_path_in_file_manager, read_clipboard_text, redact_secrets, run_machine_xray,
    snapshot_files_in_command, summarize_chat_for_memory, translate_reply_mode_async_helper,
    AgentResponse, AppConfig, AuditStore, ChatMessage, ChatRole, ClaudeEngine, CommandLogEntry,
    ConversationSummary, CostTracker, HealthPulse, LocalDiscoveryResult, MachineProfile,
    MachineXRay, MemoryEntry, MemoryStore, ModelEntry, NewCommandLog, PendingAction, ProviderKind,
    RoutingRole, ShellHistoryReport, UndoPlan, UndoRunReport,
};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

const WAKE_ADDR: &str = "127.0.0.1:47921";

/// Signals an already-running TierZero instance to pop awake & focus its prompt bar.
pub fn try_wake_existing_instance() -> bool {
    if let Ok(mut stream) = TcpStream::connect_timeout(
        &WAKE_ADDR.parse().unwrap(),
        Duration::from_millis(120),
    ) {
        let _ = stream.write_all(b"WAKE\n");
        let _ = stream.flush();
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Home,
    Chat,
    Logs,
    Memory,
    MyPc,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogsSubTab {
    Commands,
    Conversations,
    ShellHistory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddModelTab {
    ApiKey,
    Local,
}

enum WorkerEvent {
    ProgressStep(u64, String),
    AgentDone(u64, Result<AgentResponse, String>),
    TranslationReady(Option<i64>, usize, bool, String),
    MemoryArchived(Option<String>),
    UndoDone(Result<UndoRunReport, String>),
    ProfileRefreshed(MachineProfile),
    PulseUpdate(HealthPulse),
    XRayDone(MachineXRay),
    WatcherAlert(String, String),
    ExternalWake,
    LocalScanDone(LocalDiscoveryResult),
    RemoteModelsFetched(Vec<String>),
    EditModelsFetched(String, Vec<String>),
}

pub struct TierZeroApp {
    tab: ActiveTab,
    logs_subtab: LogsSubTab,
    mini_mode: bool,
    show_add_model_form: bool,
    chat_archived_to_memory: bool,
    config: AppConfig,
    profile: MachineProfile,
    memory_store: MemoryStore,
    audit_store: AuditStore,

    memories: Vec<MemoryEntry>,
    memory_search: String,
    command_logs: Vec<CommandLogEntry>,
    command_log_search: String,
    conversations: Vec<ConversationSummary>,
    shell_history: ShellHistoryReport,
    shell_search: String,

    pending_undo_plan: Option<UndoPlan>,

    show_add_memory: bool,
    new_mem_title: String,
    new_mem_category: String,
    new_mem_symptom: String,
    new_mem_root_cause: String,
    new_mem_solution: String,
    new_mem_revert: String,
    new_mem_tags: String,

    current_session_id: Option<i64>,
    session_context: Option<String>,
    messages: Vec<ChatMessage>,
    input_text: String,
    focus_command_bar: bool,
    scroll_to_new_question: bool,
    pending_action: Option<PendingAction>,
    active_run_id: u64,
    is_thinking: bool,
    thinking_label: String,
    live_steps: Vec<String>,
    cost: CostTracker,
    toast: Option<(String, Instant)>,

    // Add Model form state (supports adding many models!)
    add_model_tab: AddModelTab,
    new_api_name: String,
    new_api_key: String,
    new_api_provider: ProviderKind,
    new_api_model: String,
    show_api_key: bool,
    fetched_remote_models: Vec<String>,
    is_fetching_remote: bool,
    last_probed_key: String,

    // Inline editor for already-saved models (name + model + local URL)
    editing_model_id: Option<String>,
    editing_name_draft: String,
    editing_url_draft: String,
    editing_model_draft: String,
    editing_model_choices: Vec<String>,
    is_fetching_edit_models: bool,

    new_local_name: String,
    new_local_url: String,
    new_local_model: String,
    local_scan_status: String,
    discovered_local_models: Vec<String>,
    is_scanning_local: bool,

    pulse: HealthPulse,
    xray: MachineXRay,
    is_scanning_xray: bool,
    watcher_alert: Option<(String, String)>,
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
}

impl TierZeroApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply_theme(&cc.egui_ctx);

        let config = AppConfig::load();
        let profile = MachineProfile::load_or_collect();
        let memory_store = MemoryStore::open_default().expect("Failed to open Machine Memory DB");
        let audit_store = AuditStore::open_default().expect("Failed to open Audit/History DB");

        let memories = memory_store.list(100).unwrap_or_default();
        let command_logs = audit_store.list_commands(200, "").unwrap_or_default();
        let conversations = audit_store.list_conversations(80).unwrap_or_default();
        let shell_history =
            load_shell_history(config.shell_history_days, 200, config.redaction_enabled);

        let (tx, rx) = mpsc::channel::<WorkerEvent>();

        // 1. Instant 1-Second Machine X-Ray on startup (surfaces real findings even on a "healthy" PC!)
        let xray_tx = tx.clone();
        let xray_ctx = cc.egui_ctx.clone();
        thread::spawn(move || {
            let report = run_machine_xray();
            let _ = xray_tx.send(WorkerEvent::XRayDone(report));
            xray_ctx.request_repaint();
        });

        // 2. Localhost single-instance wake listener (`tierzero --toggle` / Global Superkey wake!)
        let wake_tx = tx.clone();
        let wake_ctx = cc.egui_ctx.clone();
        thread::spawn(move || {
            if let Ok(listener) = TcpListener::bind(WAKE_ADDR) {
                for mut stream in listener.incoming().flatten() {
                    let mut buf = [0u8; 16];
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    if let Ok(n) = stream.read(&mut buf) {
                        if n > 0 && wake_tx.send(WorkerEvent::ExternalWake).is_ok() {
                            wake_ctx.request_repaint();
                        }
                    }
                }
            }
        });

        // 3. Quiet Passive Background Watcher (12s cadence, ~0% CPU, nudges only on real crashes/spikes!)
        let pulse_tx = tx.clone();
        let repaint_ctx = cc.egui_ctx.clone();
        thread::spawn(move || {
            let mut prev_errors: Option<usize> = None;
            let mut high_cpu_streak: u8 = 0;
            let mut last_notify: Option<Instant> = None;
            let mut disk_notified = false;

            loop {
                let p = tierzero_core::tools::sample_health_pulse();
                let mut alert: Option<(String, String)> = None;

                if let Some(prev) = prev_errors {
                    if p.recent_error_count > prev {
                        let diff = p.recent_error_count - prev;
                        alert = Some((
                            format!(
                                "{} new system error{} detected just now",
                                diff,
                                if diff == 1 { "" } else { "s" }
                            ),
                            "My PC just logged a new critical system error. Check the latest logs and tell me in plain English what happened and if I need to fix it.".into(),
                        ));
                    }
                }
                prev_errors = Some(p.recent_error_count);

                if p.cpu_pct >= 90.0 {
                    high_cpu_streak = high_cpu_streak.saturating_add(1);
                } else {
                    high_cpu_streak = 0;
                }
                if alert.is_none() && high_cpu_streak == 2 {
                    alert = Some((
                        format!("CPU stuck at {:.0}% right now", p.cpu_pct),
                        "My CPU has been stuck above 90% for the last 25 seconds. Check what process is hogging CPU and whether it's stuck.".into(),
                    ));
                }

                if alert.is_none() && p.disk_used_pct >= 92.0 && !disk_notified {
                    disk_notified = true;
                    alert = Some((
                        format!("Main drive is {:.0}% full ({:.1} GB left)", p.disk_used_pct, p.disk_free_gb),
                        "My main drive is over 92% full. Find what is taking up the most space and suggest safe junk to clean.".into(),
                    ));
                }

                if pulse_tx.send(WorkerEvent::PulseUpdate(p)).is_err() {
                    break;
                }
                if let Some((headline, prompt)) = alert {
                    let can_notify = last_notify
                        .map(|t| t.elapsed() >= Duration::from_secs(600))
                        .unwrap_or(true);
                    if can_notify {
                        last_notify = Some(Instant::now());
                        send_os_notification("TierZero noticed an issue", &headline);
                    }
                    let _ = pulse_tx.send(WorkerEvent::WatcherAlert(headline, prompt));
                }
                repaint_ctx.request_repaint();
                thread::sleep(Duration::from_secs(12));
            }
        });

        let initial_pulse = HealthPulse {
            cpu_pct: 0.0,
            ram_used_gb: 0.0,
            ram_total_gb: profile.total_ram_gb,
            ram_pct: 0.0,
            gpu_short: "—".into(),
            gpu_summary: "—".into(),
            disk_free_gb: 0.0,
            disk_used_pct: 0.0,
            top_ram_process: String::new(),
            recent_error_count: 0,
            status: "healthy".into(),
            summary: "Healthy".into(),
        };

        let show_add_model_form = !config.has_any_model();
        Self {
            tab: ActiveTab::Home,
            logs_subtab: LogsSubTab::Commands,
            mini_mode: false,
            show_add_model_form,
            chat_archived_to_memory: false,
            config,
            profile,
            memory_store,
            audit_store,
            memories,
            memory_search: String::new(),
            command_logs,
            command_log_search: String::new(),
            conversations,
            shell_history,
            shell_search: String::new(),
            pending_undo_plan: None,
            show_add_memory: false,
            new_mem_title: String::new(),
            new_mem_category: "workaround".into(),
            new_mem_symptom: String::new(),
            new_mem_root_cause: String::new(),
            new_mem_solution: String::new(),
            new_mem_revert: String::new(),
            new_mem_tags: String::new(),
            current_session_id: None,
            session_context: None,
            messages: Vec::new(),
            input_text: String::new(),
            focus_command_bar: true,
            scroll_to_new_question: false,
            pending_action: None,
            active_run_id: 0,
            is_thinking: false,
            thinking_label: String::new(),
            live_steps: Vec::new(),
            cost: CostTracker::default(),
            toast: None,
            add_model_tab: AddModelTab::ApiKey,
            new_api_name: String::new(),
            new_api_key: String::new(),
            new_api_provider: ProviderKind::Gemini,
            new_api_model: String::new(),
            show_api_key: false,
            fetched_remote_models: Vec::new(),
            is_fetching_remote: false,
            last_probed_key: String::new(),
            editing_model_id: None,
            editing_name_draft: String::new(),
            editing_url_draft: String::new(),
            editing_model_draft: String::new(),
            editing_model_choices: Vec::new(),
            is_fetching_edit_models: false,
            new_local_name: String::new(),
            new_local_url: "default".into(),
            new_local_model: String::new(),
            local_scan_status: String::new(),
            discovered_local_models: Vec::new(),
            is_scanning_local: false,
            pulse: initial_pulse,
            xray: MachineXRay::default(),
            is_scanning_xray: true,
            watcher_alert: None,
            tx,
            rx,
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn ensure_session_context(&mut self) -> String {
        if let Some(ref cached) = self.session_context {
            return cached.clone();
        }
        let snap = build_initial_context_snapshot(
            &self.profile,
            &self.pulse,
            &self.memory_store,
            &self.audit_store,
            &self.config,
        );
        self.session_context = Some(snap.clone());
        snap
    }

    fn reload_memories(&mut self) {
        self.memories = if self.memory_search.trim().is_empty() {
            self.memory_store.list(100).unwrap_or_default()
        } else {
            self.memory_store
                .search(&self.memory_search, 100)
                .unwrap_or_default()
        };
    }

    fn reload_logs(&mut self) {
        self.command_logs = self
            .audit_store
            .list_commands(200, &self.command_log_search)
            .unwrap_or_default();
        self.conversations = self.audit_store.list_conversations(80).unwrap_or_default();
    }

    fn reload_shell_history(&mut self) {
        self.shell_history = load_shell_history(
            self.config.shell_history_days,
            250,
            self.config.redaction_enabled,
        );
    }

    fn ensure_session(&mut self, first_prompt: &str) -> i64 {
        if let Some(id) = self.current_session_id {
            return id;
        }
        let id = self
            .audit_store
            .create_conversation(first_prompt)
            .unwrap_or(0);
        self.current_session_id = Some(id);
        self.reload_logs();
        id
    }

    fn send_user_message(&mut self, ctx: &egui::Context, text: String) {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() || self.is_thinking {
            return;
        }
        self.tab = ActiveTab::Chat;
        self.chat_archived_to_memory = false;
        let session_id = self.ensure_session(&trimmed);
        let _ = self
            .audit_store
            .append_message(session_id, "user", &trimmed, None, None);

        self.messages.push(ChatMessage {
            role: ChatRole::User,
            text: trimmed.clone(),
            plain_text: None,
            tech_text: None,
            reasoning: None,
            model_used: None,
            tool_traces: Vec::new(),
            file_matches: Vec::new(),
            proposed_action: None,
            action_status: None,
            logged_action_id: None,
            redactions_count: 0,
        });
        self.scroll_to_new_question = true;
        self.pending_action = None;
        self.active_run_id = self.active_run_id.wrapping_add(1);
        let run_id = self.active_run_id;
        self.is_thinking = true;
        self.live_steps.clear();
        let is_first_turn = self.session_context.is_none();
        let session_context = self.ensure_session_context();
        if is_first_turn && self.config.has_any_model() {
            self.live_steps.push("Captured system snapshot".into());
        }
        self.thinking_label = if let Some(m) = self.config.resolve_model(RoutingRole::ReasoningAndFixes) {
            format!("Thinking ({})…", m.name)
        } else {
            "Checking…".into()
        };

        let history = self.messages[..self.messages.len().saturating_sub(1)].to_vec();
        let config = self.config.clone();
        let profile = self.profile.clone();
        let memory = self.memory_store.clone();
        let audit = self.audit_store.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        thread::spawn(move || {
            let engine = ClaudeEngine::new();
            let progress_tx = tx.clone();
            let progress_ctx = repaint_ctx.clone();
            let on_progress = move |step: String| {
                let _ = progress_tx.send(WorkerEvent::ProgressStep(run_id, step));
                progress_ctx.request_repaint();
            };
            let res = engine
                .ask(
                    session_id,
                    &trimmed,
                    &history,
                    &session_context,
                    &config,
                    &profile,
                    &memory,
                    &audit,
                    &on_progress,
                )
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::AgentDone(run_id, res));
            repaint_ctx.request_repaint();
        });
    }

    fn stop_active_run(&mut self) {
        if self.is_thinking {
            self.active_run_id = self.active_run_id.wrapping_add(1);
            self.is_thinking = false;
            self.thinking_label.clear();
            self.live_steps.clear();
            self.set_toast("Stopped");
        }
    }

    fn approve_pending_action(&mut self, ctx: &egui::Context) {
        let Some(mut pending) = self.pending_action.take() else {
            return;
        };
        // Pick up any inline command edits the user made right inside the TERMINAL box!
        if let Some(last) = self
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.proposed_action.is_some())
        {
            if let Some(ref edited) = last.proposed_action {
                pending.action.command = edited.command.clone();
            }
            last.action_status = Some("approved".into());
        }

        let session_id = self.current_session_id.unwrap_or(0);
        let session_context = self.ensure_session_context();
        self.active_run_id = self.active_run_id.wrapping_add(1);
        let run_id = self.active_run_id;
        self.is_thinking = true;
        self.live_steps.clear();
        self.thinking_label = format!("Running {}…", pending.action.title);

        let config = self.config.clone();
        let profile = self.profile.clone();
        let memory = self.memory_store.clone();
        let audit = self.audit_store.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        thread::spawn(move || {
            let backups = snapshot_files_in_command(&pending.action.command);
            if !backups.is_empty() {
                let _ = tx.send(WorkerEvent::ProgressStep(
                    run_id,
                    format!("Backed up {} file(s) for Undo", backups.len()),
                ));
                repaint_ctx.request_repaint();
            }
            let _ = tx.send(WorkerEvent::ProgressStep(
                run_id,
                format!("Executing: {}", pending.action.title),
            ));
            repaint_ctx.request_repaint();

            let exec_res = execute_approved_action(&pending.action);
            let (clean_out, _) = if config.redaction_enabled {
                redact_secrets(&exec_res.output)
            } else {
                (exec_res.output.clone(), 0)
            };

            let logged = audit.log_command(NewCommandLog {
                session_id,
                kind: "action".into(),
                title: pending.action.title.clone(),
                reason: pending.action.explanation.clone(),
                command: pending.action.command.clone(),
                reversibility: pending.action.reversibility.clone(),
                severity: pending.action.severity.clone(),
                undo_command: pending.action.undo_command.clone(),
                undo_hint: pending.action.undo_hint.clone(),
                needs_admin: pending.action.needs_admin,
                exit_code: exec_res.exit_code,
                output: clean_out,
                status: if exec_res.success {
                    "active".into()
                } else {
                    "failed".into()
                },
                depends_on_id: pending.action.depends_on_action_id,
                backups,
            });
            let logged_id = logged.map(|l| l.id).unwrap_or(0);

            let engine = ClaudeEngine::new();
            let progress_tx = tx.clone();
            let progress_ctx = repaint_ctx.clone();
            let on_progress = move |step: String| {
                let _ = progress_tx.send(WorkerEvent::ProgressStep(run_id, step));
                progress_ctx.request_repaint();
            };
            let res = engine
                .continue_after_action(
                    session_id,
                    &pending,
                    &exec_res,
                    logged_id,
                    &session_context,
                    &config,
                    &profile,
                    &memory,
                    &audit,
                    &on_progress,
                )
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::AgentDone(run_id, res));
            repaint_ctx.request_repaint();
        });
    }

    fn cancel_pending_action(&mut self) {
        if let Some(pending) = self.pending_action.take() {
            if let Some(last) = self
                .messages
                .iter_mut()
                .rev()
                .find(|m| m.proposed_action.is_some())
            {
                last.action_status = Some("cancelled".into());
            }
            let text = format!("Skipped \"{}\".", pending.action.title);
            if let Some(sid) = self.current_session_id {
                let _ = self
                    .audit_store
                    .append_message(sid, "assistant", &text, None, None);
            }
            self.messages.push(ChatMessage {
                role: ChatRole::Assistant,
                text: text.clone(),
                plain_text: Some(text.clone()),
                tech_text: Some(text),
                reasoning: None,
                model_used: None,
                tool_traces: Vec::new(),
                file_matches: Vec::new(),
                proposed_action: None,
                action_status: None,
                logged_action_id: None,
                redactions_count: 0,
            });
        }
    }

    fn request_undo_step(&mut self, action_id: i64) {
        match self.audit_store.plan_undo(action_id) {
            Ok(plan) => {
                self.pending_undo_plan = Some(plan);
            }
            Err(e) => {
                self.set_toast(e.to_string());
            }
        }
    }

    fn run_undo_plan(&mut self, ctx: &egui::Context, cascade_dependents: bool) {
        let Some(plan) = self.pending_undo_plan.take() else {
            return;
        };
        self.is_thinking = true;
        self.thinking_label = format!("Undoing #{}…", plan.target.id);
        let audit = self.audit_store.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        thread::spawn(move || {
            let res = audit
                .execute_undo_plan(&plan, cascade_dependents)
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::UndoDone(res));
            repaint_ctx.request_repaint();
        });
    }

    /// Clears the current chat so the user always gets a clean slate,
    /// while automatically distilling anything useful from the old chat into Machine Memory.
    fn archive_and_clear_chat(&mut self, ctx: &egui::Context) {
        if self.is_thinking {
            self.stop_active_run();
        }
        let has_meaningful_reply = self.messages.iter().any(|m| {
            m.role == ChatRole::Assistant && m.model_used.as_deref() != Some("Error")
        });
        if has_meaningful_reply && !self.chat_archived_to_memory {
            self.chat_archived_to_memory = true;
            let transcript = build_chat_transcript(&self.messages);
            let config = self.config.clone();
            let memory = self.memory_store.clone();
            let tx = self.tx.clone();
            let repaint_ctx = ctx.clone();

            thread::spawn(move || {
                let existing_titles: Vec<String> = memory
                    .list(30)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.title)
                    .collect();

                let entry = if let Some(summarizer) = config.resolve_model(RoutingRole::Summary) {
                    summarize_chat_for_memory(&summarizer, &transcript, &existing_titles)
                } else {
                    build_local_fallback_memory(&transcript)
                };

                let saved_title = entry.and_then(|e| memory.add(e).ok()).map(|m| m.title);
                let _ = tx.send(WorkerEvent::MemoryArchived(saved_title));
                repaint_ctx.request_repaint();
            });
        }

        self.messages.clear();
        self.current_session_id = None;
        self.session_context = None;
        self.pending_action = None;
        self.chat_archived_to_memory = false;
    }

    /// Continues a previously saved chat (loading both its messages AND all terminal outputs
    /// already executed during that session so follow-ups are instant).
    fn continue_saved_conversation(&mut self, ctx: &egui::Context, session_id: i64) {
        if self.current_session_id == Some(session_id) && !self.messages.is_empty() {
            self.tab = ActiveTab::Chat;
            self.focus_command_bar = true;
            return;
        }
        self.archive_and_clear_chat(ctx);
        if let Ok(stored) = self.audit_store.load_conversation_messages(session_id) {
            self.current_session_id = Some(session_id);
            let mut snap = build_initial_context_snapshot(
                &self.profile,
                &self.pulse,
                &self.memory_store,
                &self.audit_store,
                &self.config,
            );
            snap.push_str(&self.audit_store.session_commands_prompt_context(session_id, 12));
            self.session_context = Some(snap);
            self.pending_action = None;
            self.messages = stored
                .into_iter()
                .map(|m| ChatMessage {
                    role: if m.role == "user" {
                        ChatRole::User
                    } else {
                        ChatRole::Assistant
                    },
                    text: m.text.clone(),
                    plain_text: None,
                    tech_text: None,
                    reasoning: m.reasoning,
                    model_used: m.model_used,
                    tool_traces: Vec::new(),
                    file_matches: Vec::new(),
                    proposed_action: None,
                    action_status: None,
                    logged_action_id: None,
                    redactions_count: 0,
                })
                .collect();
            self.tab = ActiveTab::Chat;
            self.focus_command_bar = true;
            self.scroll_to_new_question = true;
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::ProgressStep(run_id, step) => {
                    if run_id == self.active_run_id && self.is_thinking {
                        if !self.thinking_label.is_empty() && self.thinking_label != step {
                            self.live_steps.push(std::mem::take(&mut self.thinking_label));
                        }
                        self.thinking_label = step;
                    }
                }
                WorkerEvent::PulseUpdate(p) => {
                    self.pulse = p;
                }
                WorkerEvent::XRayDone(report) => {
                    self.is_scanning_xray = false;
                    self.xray = report;
                }
                WorkerEvent::WatcherAlert(headline, prompt) => {
                    self.watcher_alert = Some((headline, prompt));
                }
                WorkerEvent::ExternalWake => {
                    if self.mini_mode {
                        self.toggle_mini_mode(ctx);
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    self.tab = ActiveTab::Home;
                    self.focus_command_bar = true;
                }
                WorkerEvent::ProfileRefreshed(p) => {
                    self.profile = p;
                    self.session_context = None;
                    self.set_toast("Profile updated");
                }
                WorkerEvent::LocalScanDone(res) => {
                    self.is_scanning_local = false;
                    self.local_scan_status = res.status;
                    self.discovered_local_models = res.models;
                    if self.new_local_model.trim().is_empty() {
                        if let Some(first) = self.discovered_local_models.first() {
                            self.new_local_model = first.clone();
                        }
                    }
                }
                WorkerEvent::RemoteModelsFetched(models) => {
                    self.is_fetching_remote = false;
                    self.fetched_remote_models = models;
                    if let Some(first) = self.fetched_remote_models.first() {
                        self.new_api_model = first.clone();
                    }
                }
                WorkerEvent::EditModelsFetched(target_id, models) => {
                    if self.editing_model_id.as_deref() == Some(target_id.as_str()) {
                        self.is_fetching_edit_models = false;
                        self.editing_model_choices = models;
                    }
                }
                WorkerEvent::TranslationReady(session_id, msg_idx, is_tech, translated) => {
                    if self.current_session_id == session_id {
                        if let Some(m) = self.messages.get_mut(msg_idx) {
                            if is_tech {
                                m.tech_text = Some(translated);
                            } else {
                                m.plain_text = Some(translated);
                            }
                        }
                    }
                }
                WorkerEvent::MemoryArchived(saved_title) => {
                    self.reload_memories();
                    self.session_context = None;
                    if saved_title.is_some() {
                        self.set_toast("Previous chat saved to Memory");
                    }
                }
                WorkerEvent::UndoDone(res) => {
                    self.is_thinking = false;
                    self.thinking_label.clear();
                    self.reload_logs();
                    match res {
                        Ok(report) => {
                            let msg = report
                                .failed_step
                                .map(|(_, err)| err)
                                .unwrap_or(report.summary);
                            self.set_toast(msg);
                        }
                        Err(e) => {
                            self.set_toast(format!("Undo error: {}", e));
                        }
                    }
                }
                WorkerEvent::AgentDone(run_id, res) => {
                    if run_id != self.active_run_id {
                        continue;
                    }
                    self.is_thinking = false;
                    self.thinking_label.clear();
                    self.live_steps.clear();
                    match res {
                        Ok(agent_resp) => {
                            self.cost.input_tokens += agent_resp.cost_delta.input_tokens;
                            self.cost.output_tokens += agent_resp.cost_delta.output_tokens;
                            self.cost.estimated_usd += agent_resp.cost_delta.estimated_usd;
                            self.pending_action = agent_resp.pending_action;

                            if let Some(sid) = self.current_session_id {
                                let _ = self.audit_store.append_message(
                                    sid,
                                    "assistant",
                                    &agent_resp.message.text,
                                    agent_resp.message.reasoning.as_deref(),
                                    agent_resp.message.model_used.as_deref(),
                                );
                            }
                            if agent_resp.memory_updated {
                                self.reload_memories();
                                self.set_toast("Saved to Memory");
                            }
                            if agent_resp.logs_updated {
                                self.reload_logs();
                            }
                            let msg_idx = self.messages.len();
                            let needs_tech = agent_resp.message.tech_text.is_none()
                                && !agent_resp.message.text.trim().is_empty();
                            let needs_plain = agent_resp.message.plain_text.is_none()
                                && !agent_resp.message.text.trim().is_empty();
                            let source_for_bg = agent_resp.message.text.clone();
                            self.messages.push(agent_resp.message);

                            // If a model omitted `<plain>` or `<tech>`, translate the missing view
                            // silently in the background so the user sees the answer with ZERO delay!
                            if needs_tech || needs_plain {
                                if let Some(translator) = self
                                    .config
                                    .resolve_model(RoutingRole::Summary)
                                    .or_else(|| self.config.resolve_model(RoutingRole::ReadOnly))
                                    .cloned()
                                {
                                    let to_tech = needs_tech;
                                    let sid = self.current_session_id;
                                    let tx = self.tx.clone();
                                    let rctx = ctx.clone();
                                    thread::spawn(move || {
                                        if let Some(tr) = translate_reply_mode_async_helper(
                                            &translator,
                                            &source_for_bg,
                                            to_tech,
                                        ) {
                                            let _ = tx.send(WorkerEvent::TranslationReady(
                                                sid, msg_idx, to_tech, tr,
                                            ));
                                            rctx.request_repaint();
                                        }
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            let err_text = format!("Model error:\n\n```\n{}\n```", err);
                            self.messages.push(ChatMessage {
                                role: ChatRole::Assistant,
                                text: err_text.clone(),
                                plain_text: Some(err_text.clone()),
                                tech_text: Some(err_text),
                                reasoning: None,
                                model_used: Some("Error".into()),
                                tool_traces: Vec::new(),
                                file_matches: Vec::new(),
                                proposed_action: None,
                                action_status: None,
                                logged_action_id: None,
                                redactions_count: 0,
                            });
                        }
                    }
                }
            }
        }
    }

    fn pulse_color(&self) -> Color32 {
        match self.pulse.status.as_str() {
            "alert" => theme::RED,
            "warn" => theme::AMBER,
            _ => theme::GREEN,
        }
    }

    fn toggle_mini_mode(&mut self, ctx: &egui::Context) {
        self.mini_mode = !self.mini_mode;
        if self.mini_mode {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(310.0, 48.0)));
        } else {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(480.0, 700.0)));
        }
    }

    fn render_mini_pill(&mut self, ctx: &egui::Context) {
        let mut inspect_alert_prompt: Option<String> = None;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(if self.watcher_alert.is_some() {
                        Color32::from_rgb(42, 20, 24)
                    } else {
                        theme::BG_SURFACE
                    })
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let dot_col = if self.watcher_alert.is_some() {
                        theme::RED
                    } else {
                        self.pulse_color()
                    };
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.5, dot_col);

                    ui.label(
                        RichText::new("TierZero")
                            .strong()
                            .size(13.5)
                            .color(theme::TEXT_PRIMARY),
                    );
                    let status_text = if let Some((ref headline, _)) = self.watcher_alert {
                        headline.chars().take(24).collect::<String>()
                    } else if self.pulse.recent_error_count > 0 {
                        format!("{} alert", self.pulse.recent_error_count)
                    } else {
                        format!(
                            "CPU {:.0}% · RAM {:.0}% · GPU {}",
                            self.pulse.cpu_pct, self.pulse.ram_pct, self.pulse.gpu_short
                        )
                    };
                    ui.label(
                        RichText::new(status_text)
                            .size(11.5)
                            .color(if self.watcher_alert.is_some() {
                                theme::RED
                            } else {
                                theme::TEXT_SECONDARY
                            }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn_label = if self.watcher_alert.is_some() {
                            "Inspect"
                        } else {
                            "Open"
                        };
                        let btn = egui::Button::new(
                            RichText::new(btn_label)
                                .color(Color32::WHITE)
                                .strong()
                                .size(12.0),
                        )
                        .fill(if self.watcher_alert.is_some() {
                            theme::RED
                        } else {
                            theme::ACCENT
                        })
                        .corner_radius(CornerRadius::same(7));
                        if ui.add(btn).clicked() {
                            if let Some((_, prompt)) = self.watcher_alert.take() {
                                inspect_alert_prompt = Some(prompt);
                            }
                            self.toggle_mini_mode(ctx);
                        }
                    });
                });
            });
        if let Some(prompt) = inspect_alert_prompt {
            self.archive_and_clear_chat(ctx);
            self.send_user_message(ctx, prompt);
        }
    }

    fn render_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Row 1: Brand + uniform compact controls
        ui.horizontal(|ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(rect.center(), 4.5, self.pulse_color());
            resp.on_hover_text(&self.pulse.summary);

            ui.label(
                RichText::new("TierZero")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );

            if self.config.has_any_model() {
                if self.cost.estimated_usd > 0.0 {
                    theme::badge(ui, &self.cost.display_cents(), theme::ACCENT, theme::ACCENT_SOFT);
                } else if let Some(primary) = self.config.resolve_model(RoutingRole::ReasoningAndFixes) {
                    theme::badge(ui, &primary.name, theme::ACCENT, theme::ACCENT_SOFT);
                }
            } else {
                theme::badge(ui, "Local", theme::AMBER, theme::AMBER_SOFT);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;

                if theme::header_pill(ui, "Mini", false, theme::TEXT_PRIMARY, theme::BG_CARD)
                    .on_hover_text("Collapse to floating bar")
                    .clicked()
                {
                    self.toggle_mini_mode(ctx);
                }

                if theme::header_pill(
                    ui,
                    if self.config.always_on_top { "Pinned" } else { "Pin" },
                    self.config.always_on_top,
                    theme::ACCENT,
                    theme::ACCENT_SOFT,
                )
                .on_hover_text("Keep window on top")
                .clicked()
                {
                    self.config.always_on_top = !self.config.always_on_top;
                    let level = if self.config.always_on_top {
                        egui::WindowLevel::AlwaysOnTop
                    } else {
                        egui::WindowLevel::Normal
                    };
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
                    let _ = self.config.save();
                }

                if theme::header_pill(
                    ui,
                    if self.config.technical_mode { "Tech" } else { "Plain" },
                    true,
                    if self.config.technical_mode {
                        theme::AMBER
                    } else {
                        theme::GREEN
                    },
                    if self.config.technical_mode {
                        theme::AMBER_SOFT
                    } else {
                        theme::GREEN_SOFT
                    },
                )
                .on_hover_text("Toggle Plain English vs Technical mode")
                .clicked()
                {
                    self.config.technical_mode = !self.config.technical_mode;
                    let _ = self.config.save();
                }

                if self.tab == ActiveTab::Chat && !self.messages.is_empty() {
                    if theme::header_pill(ui, "+ New", false, theme::TEXT_PRIMARY, theme::BG_CARD)
                        .on_hover_text("Start a fresh chat (saves old chat to Memory · Ctrl+N)")
                        .clicked()
                    {
                        self.archive_and_clear_chat(ctx);
                        self.focus_command_bar = true;
                    }
                }
            });
        });

        ui.add_space(6.0);

        // Row 2: Clean flat underline nav bar (6 dedicated sections)
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().button_padding = Vec2::new(7.0, 5.0);
            let chat_label = if self.is_thinking {
                "Chat ●".to_string()
            } else {
                "Chat".to_string()
            };
            let tabs = [
                (ActiveTab::Home, "Home".to_string()),
                (ActiveTab::Chat, chat_label),
                (
                    ActiveTab::Logs,
                    if self.command_logs.is_empty() {
                        "Logs".to_string()
                    } else {
                        format!("Logs · {}", self.command_logs.len())
                    },
                ),
                (
                    ActiveTab::Memory,
                    if self.memories.is_empty() {
                        "Memory".to_string()
                    } else {
                        format!("Memory · {}", self.memories.len())
                    },
                ),
                (ActiveTab::MyPc, "My PC".to_string()),
                (ActiveTab::Settings, "Settings".to_string()),
            ];
            for (t, label) in tabs {
                let is_sel = self.tab == t;
                if theme::nav_tab(ui, &label, is_sel).clicked() {
                    self.tab = t;
                    match t {
                        ActiveTab::Home => {
                            self.reload_logs();
                        }
                        ActiveTab::Chat => {
                            self.focus_command_bar = true;
                        }
                        ActiveTab::Memory => self.reload_memories(),
                        ActiveTab::Logs => {
                            self.reload_logs();
                            if self.logs_subtab == LogsSubTab::ShellHistory {
                                self.reload_shell_history();
                            }
                        }
                        _ => {}
                    }
                }
            }
        });

        // Quiet single-line telemetry only while actively troubleshooting in Chat
        if self.tab == ActiveTab::Chat && !self.messages.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "CPU {:.0}%  ·  RAM {:.0}%  ·  Disk {:.0}%  ·  GPU {}",
                    self.pulse.cpu_pct,
                    self.pulse.ram_pct,
                    self.pulse.disk_used_pct,
                    self.pulse.gpu_short
                ))
                .size(11.0)
                .color(theme::TEXT_MUTED),
            );
        }

        // Auto-dismissing toast notification (disappears cleanly after 3.5s, no confusing stray X button)
        if let Some((msg, shown_at)) = self.toast.clone() {
            let elapsed = shown_at.elapsed();
            if elapsed >= Duration::from_millis(3500) {
                self.toast = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
                ui.add_space(6.0);
                theme::badge(ui, &msg, theme::GREEN, theme::GREEN_SOFT);
            }
        }
    }

    fn render_command_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, is_home_palette: bool) {
        let mut to_send: Option<String> = None;
        let mut started_typing_on_home = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            let clip_btn = egui::Button::new(
                RichText::new("+ Clip")
                    .size(11.8)
                    .color(theme::TEXT_SECONDARY),
            )
            .fill(theme::BG_CARD)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(52.0, 38.0));
            if ui
                .add(clip_btn)
                .on_hover_text("Attach copied error (secrets scrubbed)")
                .clicked()
            {
                match read_clipboard_text() {
                    Ok(clip) => {
                        let (clean, _) = if self.config.redaction_enabled {
                            redact_secrets(&clip)
                        } else {
                            (clip, 0)
                        };
                        if !self.input_text.is_empty() {
                            self.input_text.push('\n');
                        }
                        self.input_text.push_str(&format!("```\n{}\n```", clean));
                        self.set_toast("Clipboard attached");
                        if is_home_palette {
                            started_typing_on_home = true;
                        }
                    }
                    Err(e) => {
                        self.set_toast(e.to_string());
                    }
                }
            }

            let box_w = (ui.available_width() - 66.0).max(120.0);
            // Shared persistent ID so typing on Home transitions seamlessly into Chat without losing focus or characters!
            let input_id = "main_chat_input";
            let placeholder = if is_home_palette {
                "Type anything to start a fresh chat… (Ctrl+K)"
            } else if self.messages.is_empty() {
                "Describe what's wrong or what you want checked…"
            } else {
                "Follow up or ask next step…"
            };

            egui::Frame::new()
                .fill(theme::BG_INPUT)
                .stroke(Stroke::new(
                    1.0_f32,
                    if is_home_palette {
                        theme::BORDER_STRONG
                    } else {
                        theme::BORDER_SUBTLE
                    },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_width((box_w - 24.0).max(80.0));
                    let resp = theme::clean_text_edit(
                        ui,
                        input_id,
                        &mut self.input_text,
                        placeholder,
                        Some(1),
                        false,
                    );
                    if self.focus_command_bar {
                        resp.request_focus();
                        self.focus_command_bar = false;
                    }
                    let enter_pressed = resp.has_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                    if enter_pressed {
                        if self.input_text.ends_with('\n') {
                            self.input_text.pop();
                        }
                        to_send = Some(std::mem::take(&mut self.input_text));
                    } else if is_home_palette && resp.changed() && !self.input_text.is_empty() {
                        started_typing_on_home = true;
                    }
                });

            if self.is_thinking && !is_home_palette {
                let stop_btn = egui::Button::new(
                    RichText::new("Stop")
                        .size(12.5)
                        .color(theme::RED)
                        .strong(),
                )
                .fill(theme::RED_SOFT)
                .stroke(Stroke::new(1.0_f32, theme::RED))
                .corner_radius(CornerRadius::same(9))
                .min_size(Vec2::new(56.0, 38.0));
                if ui.add(stop_btn).clicked() {
                    self.stop_active_run();
                }
            } else {
                let send_btn = egui::Button::new(
                    RichText::new(if is_home_palette { "Go" } else { "Send" })
                        .size(13.0)
                        .color(Color32::WHITE)
                        .strong(),
                )
                .fill(theme::ACCENT)
                .corner_radius(CornerRadius::same(9))
                .min_size(Vec2::new(56.0, 38.0));
                if ui.add(send_btn).clicked() {
                    to_send = Some(std::mem::take(&mut self.input_text));
                }
            }
        });

        if let Some(prompt) = to_send {
            if is_home_palette {
                self.archive_and_clear_chat(ctx);
            }
            self.send_user_message(ctx, prompt);
        } else if started_typing_on_home {
            // Starting to type on Home automatically opens a fresh Chat (preserving old chat in Memory)!
            self.archive_and_clear_chat(ctx);
            self.tab = ActiveTab::Chat;
            self.focus_command_bar = true;
        }
    }

    fn render_home_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut quick_prompt: Option<String> = None;
        let mut go_settings = false;
        let mut quick_undo_id: Option<i64> = None;
        let panel_w = (ui.available_width() - 10.0).max(200.0);

        ScrollArea::vertical()
            .id_salt("workbench_home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(panel_w);
                ui.set_max_width(panel_w);

                ui.add_space(4.0);
                self.render_command_bar(ctx, ui, true);

                // Passive Watcher Live Alert Banner (only appears when something actually happens!)
                if let Some((headline, alert_prompt)) = self.watcher_alert.clone() {
                    ui.add_space(10.0);
                    let card_w = (panel_w - 24.0).max(140.0);
                    let mut dismiss = false;
                    egui::Frame::new()
                        .fill(theme::RED_SOFT)
                        .stroke(Stroke::new(1.0_f32, theme::RED))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(card_w);
                            ui.set_max_width(card_w);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_max_width((card_w - 118.0).max(100.0));
                                    ui.label(
                                        RichText::new("JUST HAPPENED")
                                            .size(10.0)
                                            .strong()
                                            .color(theme::RED),
                                    );
                                    theme::wrap_label(
                                        ui,
                                        RichText::new(&headline)
                                            .size(12.8)
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if theme::ghost_button(ui, "Dismiss").clicked() {
                                            dismiss = true;
                                        }
                                        if theme::primary_button(ui, "Inspect").clicked() {
                                            quick_prompt = Some(alert_prompt);
                                            dismiss = true;
                                        }
                                    },
                                );
                            });
                        });
                    if dismiss {
                        self.watcher_alert = None;
                    }
                }

                // Instant 1-Second Machine X-Ray Card (immediate value even on a "healthy" PC!)
                ui.add_space(8.0);
                let xray_inner_w = (panel_w - 28.0).max(140.0);
                let mut rescan_xray = false;
                theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                    ui.set_min_width(xray_inner_w);
                    ui.set_max_width(xray_inner_w);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("MACHINE X-RAY")
                                .size(10.5)
                                .strong()
                                .color(theme::TEAL),
                        );
                        if !self.is_scanning_xray && self.xray.scan_ms > 0 {
                            ui.label(
                                RichText::new(format!("{}ms", self.xray.scan_ms))
                                    .size(10.5)
                                    .color(theme::TEXT_MUTED),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.is_scanning_xray {
                                ui.spinner();
                            } else if theme::ghost_button(ui, "Rescan").clicked() {
                                rescan_xray = true;
                            }
                        });
                    });

                    if self.is_scanning_xray && self.xray.findings.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Scanning crashes, reclaimable cache, and top hogs…")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                    } else if self.xray.findings.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Spotless — no recent crashes, large caches, or memory hogs found.")
                                .size(12.0)
                                .color(theme::GREEN),
                        );
                    } else {
                        for (idx, f) in self.xray.findings.iter().enumerate() {
                            if idx > 0 {
                                ui.add_space(4.0);
                                ui.separator();
                            }
                            ui.add_space(5.0);
                            let dot_col = match f.level.as_str() {
                                "alert" => theme::RED,
                                "warn" => theme::AMBER,
                                _ => theme::ACCENT,
                            };
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_max_width((xray_inner_w - 82.0).max(100.0));
                                    ui.horizontal(|ui| {
                                        let (dr, _) = ui.allocate_exact_size(
                                            Vec2::splat(8.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().circle_filled(dr.center(), 3.5, dot_col);
                                        ui.vertical(|ui| {
                                            ui.set_max_width((xray_inner_w - 98.0).max(90.0));
                                            theme::wrap_label(
                                                ui,
                                                RichText::new(&f.headline)
                                                    .size(12.6)
                                                    .strong()
                                                    .color(theme::TEXT_PRIMARY),
                                            );
                                        });
                                    });
                                    theme::wrap_label(
                                        ui,
                                        RichText::new(&f.detail)
                                            .size(11.3)
                                            .color(theme::TEXT_MUTED),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let btn = egui::Button::new(
                                            RichText::new(&f.action_label)
                                                .size(11.5)
                                                .strong()
                                                .color(theme::ACCENT),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE);
                                        if ui
                                            .add(btn)
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            quick_prompt = Some(f.prompt.clone());
                                        }
                                    },
                                );
                            });
                        }
                    }
                });
                if rescan_xray {
                    self.is_scanning_xray = true;
                    let tx = self.tx.clone();
                    let rctx = ctx.clone();
                    thread::spawn(move || {
                        let report = run_machine_xray();
                        let _ = tx.send(WorkerEvent::XRayDone(report));
                        rctx.request_repaint();
                    });
                }

                ui.add_space(8.0);

                // 2x2 Actionable Live Bento Grid
                let tile_w = ((panel_w - 10.0) / 2.0).max(120.0);
                let health_dot = self.pulse_color();
                let health_metric = if self.pulse.recent_error_count > 0 {
                    format!("{} alert(s)", self.pulse.recent_error_count)
                } else {
                    "Healthy".into()
                };
                let health_sub = format!(
                    "CPU {:.0}% · RAM {:.0}% · GPU {}",
                    self.pulse.cpu_pct, self.pulse.ram_pct, self.pulse.gpu_short
                );

                let disk_dot = if self.pulse.disk_used_pct > 88.0 {
                    theme::RED
                } else if self.pulse.disk_used_pct > 75.0 {
                    theme::AMBER
                } else {
                    theme::ACCENT
                };
                let disk_metric = format!("{:.0} GB free", self.pulse.disk_free_gb);
                let disk_sub = format!("{:.0}% used · Find hogs", self.pulse.disk_used_pct);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if theme::bento_tile(
                        ui,
                        tile_w,
                        health_dot,
                        "System Health",
                        &health_metric,
                        &health_sub,
                    )
                    .clicked()
                    {
                        quick_prompt = Some(
                            "Check recent crashes, errors, and anything slowing down my PC.".into(),
                        );
                    }
                    if theme::bento_tile(
                        ui,
                        tile_w,
                        disk_dot,
                        "Storage",
                        &disk_metric,
                        &disk_sub,
                    )
                    .clicked()
                    {
                        quick_prompt =
                            Some("What is taking up the most disk space on my PC?".into());
                    }
                });

                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let audio_short = self
                        .profile
                        .audio_stack
                        .split(' ')
                        .next()
                        .unwrap_or("Audio");
                    if theme::bento_tile(
                        ui,
                        tile_w,
                        theme::GREEN,
                        "Audio & Wi-Fi",
                        audio_short,
                        "Check mic, sound & network",
                    )
                    .clicked()
                    {
                        quick_prompt = Some(
                            "Check my audio devices, microphone, and Wi-Fi / network status."
                                .into(),
                        );
                    }
                    if theme::bento_tile(
                        ui,
                        tile_w,
                        theme::ACCENT,
                        "Find Files",
                        "Instant search",
                        "PDFs, docs & downloads",
                    )
                    .clicked()
                    {
                        quick_prompt = Some(
                            "Show me my most recently modified PDF and document files.".into(),
                        );
                    }
                });

                // Active Undoable Change Banner
                if let Some(last_fix) = self
                    .command_logs
                    .iter()
                    .find(|c| c.kind == "action" && c.status == "active")
                    .cloned()
                {
                    ui.add_space(8.0);
                    let card_w = (panel_w - 24.0).max(140.0);
                    egui::Frame::new()
                        .fill(theme::BG_SURFACE)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(card_w);
                            ui.set_max_width(card_w);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_max_width((card_w - 64.0).max(100.0));
                                    ui.label(
                                        RichText::new("LAST APPLIED FIX")
                                            .size(10.0)
                                            .strong()
                                            .color(theme::TEXT_MUTED),
                                    );
                                    theme::wrap_label(
                                        ui,
                                        RichText::new(&last_fix.title)
                                            .size(12.8)
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let can_undo = last_fix.reversibility != "irreversible"
                                            && (!last_fix.undo_command.trim().is_empty()
                                                || !last_fix.backups.is_empty());
                                        if can_undo && theme::ghost_button(ui, "Undo").clicked() {
                                            quick_undo_id = Some(last_fix.id);
                                        }
                                    },
                                );
                            });
                        });
                }

                // Quiet keyboard shortcut hints + model prompt
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    theme::kbd_hint(ui, "Ctrl+K");
                    ui.label(RichText::new("focus").size(11.0).color(theme::TEXT_MUTED));
                    ui.add_space(6.0);
                    theme::kbd_hint(ui, "Ctrl+N");
                    ui.label(RichText::new("new chat").size(11.0).color(theme::TEXT_MUTED));
                    if !self.config.has_any_model() {
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let key_btn = egui::Button::new(
                                    RichText::new("Add AI model →")
                                        .size(11.5)
                                        .color(theme::ACCENT),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE);
                                if ui.add(key_btn).clicked() {
                                    go_settings = true;
                                }
                            },
                        );
                    }
                });
                ui.add_space(8.0);
            });

        if go_settings {
            self.tab = ActiveTab::Settings;
        }
        if let Some(uid) = quick_undo_id {
            self.tab = ActiveTab::Logs;
            self.logs_subtab = LogsSubTab::Commands;
            self.request_undo_step(uid);
        }
        if let Some(prompt) = quick_prompt {
            self.archive_and_clear_chat(ctx);
            self.send_user_message(ctx, prompt);
        }
    }

    fn render_chat_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut approve_clicked = false;
        let mut cancel_clicked = false;
        let mut copy_toast: Option<String> = None;
        let mut continue_conv_id: Option<i64> = None;
        // Reserve 10px for vertical scrollbar so nothing inside ever clips on the right!
        let panel_w = (ui.available_width() - 10.0).max(200.0);
        let tech_mode = self.config.technical_mode;
        let last_user_idx = self
            .messages
            .iter()
            .rposition(|m| m.role == ChatRole::User);

        if self.messages.is_empty() && !self.is_thinking {
            ScrollArea::vertical()
                .id_salt("chat_empty_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(panel_w);
                    ui.set_max_width(panel_w);
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("Ready to help")
                                .size(16.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(6.0);
                        let mem_note = if self.memories.is_empty() {
                            "Your PC specs are already loaded. Ask anything below.".to_string()
                        } else {
                            format!(
                                "Your PC specs and {} saved Memory note{} are already loaded.",
                                self.memories.len(),
                                if self.memories.len() == 1 { "" } else { "s" }
                            )
                        };
                        theme::wrap_label(
                            ui,
                            RichText::new(mem_note)
                                .size(12.5)
                                .color(theme::TEXT_MUTED),
                        );
                    });

                    if !self.conversations.is_empty() {
                        ui.add_space(22.0);
                        let inner_w = (panel_w - 28.0).max(140.0);
                        theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                            ui.set_min_width(inner_w);
                            ui.set_max_width(inner_w);
                            ui.label(
                                RichText::new("CONTINUE A PREVIOUS CHAT")
                                    .size(10.5)
                                    .strong()
                                    .color(theme::TEXT_MUTED),
                            );
                            for (i, conv) in self.conversations.iter().take(4).enumerate() {
                                if i > 0 {
                                    ui.add_space(4.0);
                                    ui.separator();
                                }
                                ui.add_space(5.0);
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.set_max_width((inner_w - 86.0).max(100.0));
                                        theme::wrap_label(
                                            ui,
                                            RichText::new(&conv.title)
                                                .size(12.8)
                                                .strong()
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {} msg{}",
                                                conv.updated_at,
                                                conv.message_count,
                                                if conv.message_count == 1 { "" } else { "s" }
                                            ))
                                            .size(11.0)
                                            .color(theme::TEXT_MUTED),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let btn = egui::Button::new(
                                                RichText::new("Continue →")
                                                    .size(11.5)
                                                    .strong()
                                                    .color(theme::ACCENT),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE);
                                            if ui
                                                .add(btn)
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                continue_conv_id = Some(conv.id);
                                            }
                                        },
                                    );
                                });
                            }
                        });
                    }
                });
        } else {
            // === STRUCTURED INCIDENT TIMELINE (Never yanks user to bottom!) ===
            ScrollArea::vertical()
                .id_salt("chat_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(panel_w);
                    ui.set_max_width(panel_w);

                    for (idx, msg) in self.messages.iter_mut().enumerate() {
                        let is_user = msg.role == ChatRole::User;
                        ui.add_space(if is_user { 14.0 } else { 8.0 });

                        if is_user {
                            // Full-width crisp Issue Header with exact-height left accent stripe
                            let inner_w = (panel_w - 28.0).max(120.0);
                            let resp = egui::Frame::new()
                                .fill(theme::BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(9))
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_min_width(inner_w);
                                    ui.set_max_width(inner_w);
                                    render_formatted_text(ui, inner_w, &msg.text, &mut copy_toast);
                                });
                            let r = resp.response.rect;
                            ui.painter().line_segment(
                                [
                                    egui::pos2(r.left() + 2.0, r.top() + 7.0),
                                    egui::pos2(r.left() + 2.0, r.bottom() - 7.0),
                                ],
                                Stroke::new(3.0_f32, theme::ACCENT),
                            );
                            // Scroll once to the top of a newly submitted question so answers unfold right beneath it
                            if self.scroll_to_new_question && last_user_idx == Some(idx) {
                                resp.response.scroll_to_me(Some(egui::Align::TOP));
                                self.scroll_to_new_question = false;
                            }
                        } else {
                            // Timeline Steps FIRST (full-width progressive disclosure)
                            if !msg.tool_traces.is_empty() {
                                let inner_w = (panel_w - 24.0).max(120.0);
                                egui::Frame::new()
                                    .fill(theme::BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(9))
                                    .inner_margin(Margin::symmetric(12, 8))
                                    .show(ui, |ui| {
                                        ui.set_min_width(inner_w);
                                        ui.set_max_width(inner_w);
                                        egui::CollapsingHeader::new(
                                            RichText::new(format!(
                                                "●  {} terminal check{} completed",
                                                msg.tool_traces.len(),
                                                if msg.tool_traces.len() == 1 { "" } else { "s" }
                                            ))
                                            .size(12.0)
                                            .color(theme::GREEN),
                                        )
                                        .id_salt(format!("trace_{}", idx))
                                        .default_open(tech_mode)
                                        .show(ui, |ui| {
                                            let body_w = (inner_w - 22.0).max(100.0);
                                            ui.set_max_width(body_w);
                                            for (t_idx, t) in msg.tool_traces.iter().enumerate() {
                                                ui.add_space(5.0);
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new("●")
                                                            .size(8.5)
                                                            .color(theme::GREEN),
                                                    );
                                                    ui.vertical(|ui| {
                                                        ui.set_max_width(
                                                            (body_w - 18.0).max(80.0),
                                                        );
                                                        theme::wrap_label(
                                                            ui,
                                                            RichText::new(&t.summary)
                                                                .size(12.0)
                                                                .color(theme::TEXT_PRIMARY),
                                                        );
                                                    });
                                                });
                                                if let Some(ref c) = t.command {
                                                    ui.add_space(3.0);
                                                    theme::command_box(
                                                        ui,
                                                        &format!("trace_cmd_{}_{}", idx, t_idx),
                                                        c,
                                                        false,
                                                        &mut copy_toast,
                                                    );
                                                }
                                                ui.add_space(3.0);
                                                let out_w = (body_w - 16.0).max(80.0);
                                                egui::Frame::new()
                                                    .fill(theme::BG_TERMINAL)
                                                    .corner_radius(CornerRadius::same(6))
                                                    .inner_margin(Margin::same(8))
                                                    .show(ui, |ui| {
                                                        ui.set_min_width(out_w);
                                                        ui.set_max_width(out_w);
                                                        theme::wrap_mono_label(
                                                            ui,
                                                            &t.raw_output,
                                                            11.0,
                                                            theme::TEXT_SECONDARY,
                                                        );
                                                    });
                                            }
                                        });
                                    });
                                ui.add_space(8.0);
                            }

                            // Calm Diagnostic Verdict (dynamically renders Plain or Tech!)
                            let verdict_w = (panel_w - 8.0).max(120.0);
                            let visible_text = msg.display_text(tech_mode).to_string();
                            egui::Frame::new()
                                .inner_margin(Margin::symmetric(4, 2))
                                .show(ui, |ui| {
                                    ui.set_min_width(verdict_w);
                                    ui.set_max_width(verdict_w);

                                    if msg.redactions_count > 0 {
                                        theme::badge(
                                            ui,
                                            &format!(
                                                "{} secret{} redacted",
                                                msg.redactions_count,
                                                if msg.redactions_count == 1 { "" } else { "s" }
                                            ),
                                            theme::GREEN,
                                            theme::GREEN_SOFT,
                                        );
                                        ui.add_space(4.0);
                                    }

                                    render_formatted_text(
                                        ui,
                                        verdict_w,
                                        &visible_text,
                                        &mut copy_toast,
                                    );

                                    if !visible_text.trim().is_empty() {
                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            if let Some(ref m) = msg.model_used {
                                                ui.label(
                                                    RichText::new(m)
                                                        .size(10.5)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if theme::ghost_button(ui, "Copy").clicked() {
                                                        ui.ctx().copy_text(visible_text.clone());
                                                        copy_toast = Some("Copied reply".into());
                                                    }
                                                },
                                            );
                                        });
                                    }

                                    if let Some(ref reasoning) = msg.reasoning {
                                        ui.add_space(4.0);
                                        egui::CollapsingHeader::new(
                                            RichText::new("Reasoning")
                                                .size(11.5)
                                                .color(theme::TEXT_MUTED),
                                        )
                                        .id_salt(format!("reason_{}", idx))
                                        .show(ui, |ui| {
                                            let r_w = (verdict_w - 36.0).max(100.0);
                                            egui::Frame::new()
                                                .fill(theme::BG_SURFACE)
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::same(10))
                                                .show(ui, |ui| {
                                                    ui.set_min_width(r_w);
                                                    ui.set_max_width(r_w);
                                                    theme::wrap_label(
                                                        ui,
                                                        RichText::new(reasoning)
                                                            .size(12.0)
                                                            .color(theme::TEXT_SECONDARY),
                                                    );
                                                });
                                        });
                                    }

                                    if !msg.file_matches.is_empty() {
                                        ui.add_space(8.0);
                                        let fm_w = (verdict_w - 24.0).max(100.0);
                                        for f in &msg.file_matches {
                                            egui::Frame::new()
                                                .fill(theme::BG_CARD)
                                                .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::symmetric(12, 8))
                                                .show(ui, |ui| {
                                                    ui.set_min_width(fm_w);
                                                    ui.set_max_width(fm_w);
                                                    ui.horizontal(|ui| {
                                                        ui.vertical(|ui| {
                                                            ui.set_max_width(
                                                                (fm_w - 64.0).max(80.0),
                                                            );
                                                            theme::wrap_label(
                                                                ui,
                                                                RichText::new(&f.name)
                                                                    .strong()
                                                                    .size(13.0)
                                                                    .color(theme::TEXT_PRIMARY),
                                                            );
                                                            theme::wrap_label(
                                                                ui,
                                                                RichText::new(format!(
                                                                    "{} · {}",
                                                                    tierzero_core::tools::format_bytes(
                                                                        f.size_bytes
                                                                    ),
                                                                    f.modified
                                                                ))
                                                                .size(11.5)
                                                                .color(theme::TEXT_MUTED),
                                                            );
                                                        });
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                if theme::ghost_button(ui, "Open")
                                                                    .clicked()
                                                                {
                                                                    let _ =
                                                                        open_path_in_file_manager(
                                                                            &f.path,
                                                                        );
                                                                }
                                                            },
                                                        );
                                                    });
                                                });
                                            ui.add_space(4.0);
                                        }
                                    }

                                    // Risk-Calibrated Checkpoint Card with Inline Command Editing & Point-of-No-Return Bar
                                    let is_pending = msg.action_status.as_deref() == Some("pending")
                                        && self.pending_action.is_some();
                                    if let Some(ref mut action) = msg.proposed_action {
                                        ui.add_space(10.0);
                                        let is_irreversible = action.reversibility
                                            == "irreversible"
                                            || action.severity == "catastrophic";
                                        let border = if is_irreversible {
                                            theme::RED
                                        } else {
                                            theme::BORDER_STRONG
                                        };
                                        let bg = if is_irreversible {
                                            Color32::from_rgb(34, 16, 20)
                                        } else {
                                            theme::BG_CARD
                                        };
                                        let act_w = (verdict_w - 28.0).max(120.0);

                                        egui::Frame::new()
                                            .fill(bg)
                                            .stroke(Stroke::new(
                                                if is_irreversible { 1.5_f32 } else { 1.0_f32 },
                                                border,
                                            ))
                                            .corner_radius(CornerRadius::same(10))
                                            .inner_margin(Margin::symmetric(14, 12))
                                            .show(ui, |ui| {
                                                ui.set_min_width(act_w);
                                                ui.set_max_width(act_w);

                                                if is_irreversible {
                                                    egui::Frame::new()
                                                        .fill(theme::RED_SOFT)
                                                        .corner_radius(CornerRadius::same(6))
                                                        .inner_margin(Margin::symmetric(8, 4))
                                                        .show(ui, |ui| {
                                                            theme::wrap_label(
                                                                ui,
                                                                RichText::new(
                                                                    "POINT OF NO RETURN — IRREVERSIBLE ACTION",
                                                                )
                                                                .size(10.5)
                                                                .strong()
                                                                .color(theme::RED),
                                                            );
                                                        });
                                                    ui.add_space(6.0);
                                                }

                                                theme::wrap_label(
                                                    ui,
                                                    RichText::new(&action.title)
                                                        .strong()
                                                        .size(14.0)
                                                        .color(theme::TEXT_PRIMARY),
                                                );
                                                ui.add_space(4.0);
                                                ui.horizontal_wrapped(|ui| {
                                                    if !is_irreversible {
                                                        theme::badge(
                                                            ui,
                                                            "UNDOABLE",
                                                            theme::GREEN,
                                                            theme::GREEN_SOFT,
                                                        );
                                                    }
                                                    if action.needs_admin {
                                                        theme::badge(
                                                            ui,
                                                            "ADMIN",
                                                            theme::AMBER,
                                                            theme::AMBER_SOFT,
                                                        );
                                                    }
                                                });

                                                ui.add_space(6.0);
                                                theme::wrap_label(
                                                    ui,
                                                    RichText::new(&action.explanation)
                                                        .size(13.0)
                                                        .color(theme::TEXT_SECONDARY),
                                                );

                                                if !action.consequence_plain.trim().is_empty() {
                                                    ui.add_space(6.0);
                                                    theme::wrap_label(
                                                        ui,
                                                        RichText::new(&action.consequence_plain)
                                                            .size(12.5)
                                                            .strong()
                                                            .color(if is_irreversible {
                                                                theme::RED
                                                            } else {
                                                                theme::TEXT_PRIMARY
                                                            }),
                                                    );
                                                }

                                                if tech_mode || is_irreversible {
                                                    ui.add_space(8.0);
                                                    theme::command_box_editable(
                                                        ui,
                                                        &format!("act_cmd_{}", idx),
                                                        &mut action.command,
                                                        is_pending,
                                                        is_irreversible,
                                                        &mut copy_toast,
                                                    );
                                                } else {
                                                    ui.add_space(6.0);
                                                    egui::CollapsingHeader::new(
                                                        RichText::new(if is_pending {
                                                            "Inspect / edit terminal command"
                                                        } else {
                                                            "Terminal command"
                                                        })
                                                        .size(11.5)
                                                        .color(theme::TEXT_MUTED),
                                                    )
                                                    .id_salt(format!("cmd_prev_{}", idx))
                                                    .show(ui, |ui| {
                                                        theme::command_box_editable(
                                                            ui,
                                                            &format!("act_cmd_{}", idx),
                                                            &mut action.command,
                                                            is_pending,
                                                            false,
                                                            &mut copy_toast,
                                                        );
                                                    });
                                                }

                                                ui.add_space(10.0);
                                                match msg.action_status.as_deref() {
                                                    Some("pending") if is_pending => {
                                                        ui.horizontal(|ui| {
                                                            let btn_label = if is_irreversible {
                                                                "I Understand — Run Anyway"
                                                            } else {
                                                                "Run Fix"
                                                            };
                                                            let approve = egui::Button::new(
                                                                RichText::new(btn_label)
                                                                    .color(Color32::WHITE)
                                                                    .strong(),
                                                            )
                                                            .fill(if is_irreversible {
                                                                Color32::from_rgb(190, 45, 55)
                                                            } else {
                                                                theme::ACCENT
                                                            });
                                                            if ui.add(approve).clicked() {
                                                                approve_clicked = true;
                                                            }
                                                            if theme::ghost_button(ui, "Cancel")
                                                                .clicked()
                                                            {
                                                                cancel_clicked = true;
                                                            }
                                                        });
                                                    }
                                                    Some("approved") => {
                                                        theme::badge(
                                                            ui,
                                                            "Executed",
                                                            theme::GREEN,
                                                            theme::GREEN_SOFT,
                                                        );
                                                    }
                                                    Some("cancelled") => {
                                                        theme::badge(
                                                            ui,
                                                            "Cancelled",
                                                            theme::TEXT_MUTED,
                                                            theme::BG_SURFACE,
                                                        );
                                                    }
                                                    _ => {}
                                                }
                                            });
                                    }
                                });
                        }
                    }

                    // Live Step Timeline while actively running (clean full-width card)
                    if self.is_thinking {
                        ui.add_space(10.0);
                        let inner_w = (panel_w - 28.0).max(120.0);
                        egui::Frame::new()
                            .fill(theme::BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_min_width(inner_w);
                                ui.set_max_width(inner_w);
                                for done_step in &self.live_steps {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("●")
                                                .size(8.5)
                                                .color(theme::GREEN),
                                        );
                                        ui.vertical(|ui| {
                                            ui.set_max_width((inner_w - 22.0).max(80.0));
                                            theme::wrap_label(
                                                ui,
                                                RichText::new(done_step)
                                                    .size(12.0)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                        });
                                    });
                                }
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.vertical(|ui| {
                                        ui.set_max_width((inner_w - 26.0).max(80.0));
                                        theme::wrap_label(
                                            ui,
                                            RichText::new(&self.thinking_label)
                                                .size(12.5)
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                    });
                                });
                            });
                    }
                    ui.add_space(12.0);
                });
        }

        if let Some(t) = copy_toast {
            self.set_toast(t);
        }
        if let Some(cid) = continue_conv_id {
            self.continue_saved_conversation(ctx, cid);
        }
        if approve_clicked {
            self.approve_pending_action(ctx);
        }
        if cancel_clicked {
            self.cancel_pending_action();
        }
    }

    fn render_logs_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if theme::segmented_bar(
            ui,
            &[
                (LogsSubTab::Commands, "Commands"),
                (LogsSubTab::Conversations, "Chats"),
                (LogsSubTab::ShellHistory, "Your Terminal"),
            ],
            &mut self.logs_subtab,
        ) {
            match self.logs_subtab {
                LogsSubTab::Commands | LogsSubTab::Conversations => self.reload_logs(),
                LogsSubTab::ShellHistory => self.reload_shell_history(),
            }
        }
        ui.add_space(10.0);

        match self.logs_subtab {
            LogsSubTab::Commands => self.render_command_log_subtab(ctx, ui),
            LogsSubTab::Conversations => self.render_conversations_subtab(ctx, ui),
            LogsSubTab::ShellHistory => self.render_shell_history_subtab(ui),
        }
    }

    fn render_command_log_subtab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if let Some(plan) = self.pending_undo_plan.clone() {
            let has_cascade = !plan.dependent_steps.is_empty();
            let has_irreversible = !plan.irreversible_warnings.is_empty();

            egui::Frame::new()
                .fill(if has_cascade || has_irreversible {
                    Color32::from_rgb(48, 22, 22)
                } else {
                    theme::BG_CARD
                })
                .stroke(Stroke::new(
                    1.5_f32,
                    if has_cascade || has_irreversible {
                        theme::AMBER
                    } else {
                        theme::ACCENT
                    },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(if has_cascade {
                            format!(
                                "{} newer change(s) happened after step #{}",
                                plan.dependent_steps.len(),
                                plan.target.id
                            )
                        } else {
                            format!("Undo #{}: {}", plan.target.id, plan.target.title)
                        })
                        .strong()
                        .size(13.5)
                        .color(if has_cascade {
                            theme::AMBER
                        } else {
                            theme::TEXT_PRIMARY
                        }),
                    );
                    if has_cascade {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Undoing in reverse order:")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        for dep in &plan.dependent_steps {
                            let tag = if dep.undo_command.trim().is_empty() {
                                " [NO AUTO-UNDO]"
                            } else {
                                ""
                            };
                            ui.label(
                                RichText::new(format!("• #{} {}{}", dep.id, dep.title, tag))
                                    .size(12.0)
                                    .color(if tag.is_empty() {
                                        theme::TEXT_PRIMARY
                                    } else {
                                        theme::RED
                                    }),
                            );
                        }
                        ui.label(
                            RichText::new(format!("• #{} {}", plan.target.id, plan.target.title))
                                .size(12.0)
                                .strong(),
                        );
                    }
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let total = plan.dependent_steps.len() + 1;
                        let label = if has_cascade {
                            format!("Undo All {} Steps", total)
                        } else {
                            "Undo Step".into()
                        };
                        let primary = egui::Button::new(
                            RichText::new(label).color(Color32::WHITE).strong(),
                        )
                        .fill(theme::ACCENT);
                        if ui.add_enabled(!has_irreversible, primary).clicked() {
                            self.run_undo_plan(ctx, true);
                        }
                        if has_cascade && !plan.target.undo_command.trim().is_empty() {
                            if ui.button("Undo Only This").clicked() {
                                self.run_undo_plan(ctx, false);
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            self.pending_undo_plan = None;
                        }
                    });
                });
            ui.add_space(8.0);
        }

        ui.horizontal(|ui| {
            let w = (ui.available_width() - 74.0).max(120.0);
            theme::input_frame().show(ui, |ui| {
                ui.set_width(w - 24.0);
                if theme::clean_text_edit(
                    ui,
                    "cmd_log_search",
                    &mut self.command_log_search,
                    "Filter commands…",
                    None,
                    false,
                )
                .changed()
                {
                    self.reload_logs();
                }
            });
            if ui.button("Refresh").clicked() {
                self.reload_logs();
            }
        });
        ui.add_space(8.0);

        let mut undo_clicked_id: Option<i64> = None;
        let mut copy_toast: Option<String> = None;

        let log_w = ui.available_width().max(200.0);
        ScrollArea::vertical()
            .id_salt("cmd_log_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(log_w);
                ui.set_max_width(log_w);
                if self.command_logs.is_empty() {
                    ui.add_space(20.0);
                    ui.label(
                        RichText::new("No commands logged yet.")
                            .size(13.0)
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for entry in &self.command_logs {
                        let inner_w = (log_w - 28.0).max(140.0);
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_min_width(inner_w);
                            ui.set_max_width(inner_w);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("#{}", entry.id))
                                        .strong()
                                        .size(12.0)
                                        .color(theme::TEXT_MUTED),
                                );
                                let (k_label, k_fg, k_bg) = match entry.kind.as_str() {
                                    "action" => ("FIX", theme::AMBER, theme::AMBER_SOFT),
                                    "undo" => ("UNDO", theme::ACCENT, theme::ACCENT_SOFT),
                                    _ => ("READ", theme::GREEN, theme::GREEN_SOFT),
                                };
                                theme::badge(ui, k_label, k_fg, k_bg);

                                if entry.kind == "action" {
                                    match entry.status.as_str() {
                                        "undone" => theme::badge(
                                            ui,
                                            "UNDONE",
                                            theme::TEXT_MUTED,
                                            theme::BG_SURFACE,
                                        ),
                                        "failed" => {
                                            theme::badge(ui, "FAILED", theme::RED, theme::RED_SOFT)
                                        }
                                        _ => {}
                                    }
                                }

                                if !entry.backups.is_empty() {
                                    theme::badge(
                                        ui,
                                        &format!(
                                            "{} backed up",
                                            entry.backups.len()
                                        ),
                                        theme::GREEN,
                                        theme::GREEN_SOFT,
                                    );
                                }

                                ui.label(
                                    RichText::new(&entry.created_at)
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                );

                                if entry.kind == "action" && entry.status == "active" {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let can_undo =
                                                entry.reversibility != "irreversible"
                                                    && (!entry.undo_command.trim().is_empty()
                                                        || !entry.backups.is_empty());
                                            if can_undo {
                                                if theme::ghost_button(ui, "Undo").clicked() {
                                                    undo_clicked_id = Some(entry.id);
                                                }
                                            } else {
                                                theme::badge(
                                                    ui,
                                                    "IRREVERSIBLE",
                                                    theme::RED,
                                                    theme::RED_SOFT,
                                                );
                                            }
                                        },
                                    );
                                }
                            });

                            ui.add_space(6.0);
                            theme::wrap_label(
                                ui,
                                RichText::new(&entry.reason)
                                    .size(13.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.add_space(5.0);
                            theme::command_box(
                                ui,
                                &format!("log_cmd_{}", entry.id),
                                &entry.command,
                                false,
                                &mut copy_toast,
                            );

                            ui.add_space(4.0);
                            egui::CollapsingHeader::new(
                                RichText::new(format!("Output (exit {})", entry.exit_code))
                                    .size(11.5)
                                    .color(theme::TEXT_MUTED),
                            )
                            .id_salt(format!("log_out_{}", entry.id))
                            .show(ui, |ui| {
                                egui::Frame::new()
                                    .fill(theme::BG_TERMINAL)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        theme::wrap_label(
                                            ui,
                                            RichText::new(&entry.output)
                                                .monospace()
                                                .size(11.0)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                    });
                            });
                        });
                        ui.add_space(6.0);
                    }
                }
            });

        if let Some(t) = copy_toast {
            self.set_toast(t);
        }
        if let Some(id) = undo_clicked_id {
            self.request_undo_step(id);
        }
    }

    fn render_conversations_subtab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut continue_id: Option<i64> = None;
        let mut delete_id: Option<i64> = None;
        let conv_w = ui.available_width().max(200.0);

        ScrollArea::vertical()
            .id_salt("conv_log_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(conv_w);
                ui.set_max_width(conv_w);
                if self.conversations.is_empty() {
                    ui.add_space(20.0);
                    ui.label(
                        RichText::new("No past chats logged yet.")
                            .size(13.0)
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for c in &self.conversations {
                        let inner_w = (conv_w - 28.0).max(140.0);
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_min_width(inner_w);
                            ui.set_max_width(inner_w);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {} msg{}",
                                        c.updated_at,
                                        c.message_count,
                                        if c.message_count == 1 { "" } else { "s" }
                                    ))
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if theme::danger_ghost_button(ui, "Delete").clicked() {
                                            delete_id = Some(c.id);
                                        }
                                        if theme::ghost_button(ui, "Continue").clicked() {
                                            continue_id = Some(c.id);
                                        }
                                    },
                                );
                            });
                            ui.add_space(3.0);
                            theme::wrap_label(
                                ui,
                                RichText::new(&c.title)
                                    .strong()
                                    .size(13.5)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.add_space(4.0);
                            egui::CollapsingHeader::new(
                                RichText::new("View transcript")
                                    .size(11.5)
                                    .color(theme::TEXT_MUTED),
                            )
                            .id_salt(format!("conv_view_{}", c.id))
                            .show(ui, |ui| {
                                if let Ok(msgs) = self.audit_store.load_conversation_messages(c.id) {
                                    for m in msgs {
                                        ui.add_space(4.0);
                                        let who = if m.role == "user" { "You" } else { "TierZero" };
                                        let col = if m.role == "user" {
                                            theme::ACCENT
                                        } else {
                                            theme::GREEN
                                        };
                                        ui.label(RichText::new(who).size(11.0).strong().color(col));
                                        theme::wrap_label(
                                            ui,
                                            RichText::new(&m.text)
                                                .size(12.0)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                    }
                                }
                            });
                        });
                        ui.add_space(6.0);
                    }
                }
            });

        if let Some(id) = continue_id {
            self.continue_saved_conversation(ctx, id);
        }
        if let Some(id) = delete_id {
            let _ = self.audit_store.delete_conversation(id);
            if self.current_session_id == Some(id) {
                self.current_session_id = None;
                self.messages.clear();
            }
            self.reload_logs();
        }
    }

    fn render_shell_history_subtab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let mut days = self.config.shell_history_days;
            if theme::segmented_bar(
                ui,
                &[(1, "1d"), (3, "3d"), (7, "7d"), (30, "30d"), (0, "All")],
                &mut days,
            ) {
                self.config.shell_history_days = days;
                let _ = self.config.save();
                self.reload_shell_history();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::ghost_button(ui, "Refresh").clicked() {
                    self.reload_shell_history();
                }
            });
        });

        ui.add_space(4.0);
        theme::wrap_label(
            ui,
            RichText::new(&self.shell_history.note)
                .size(11.5)
                .color(theme::TEXT_MUTED),
        );

        ui.add_space(6.0);
        theme::input_frame().show(ui, |ui| {
            theme::clean_text_edit(
                ui,
                "shell_search_input",
                &mut self.shell_search,
                "Search your terminal history…",
                None,
                false,
            );
        });
        ui.add_space(8.0);

        let filter = self.shell_search.trim().to_lowercase();
        let sh_w = ui.available_width().max(200.0);
        let card_inner_w = (sh_w - 24.0).max(140.0);
        ScrollArea::vertical()
            .id_salt("shell_hist_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(sh_w);
                ui.set_max_width(sh_w);
                let mut shown = 0usize;
                for entry in &self.shell_history.entries {
                    if !filter.is_empty() && !entry.command.to_lowercase().contains(&filter) {
                        continue;
                    }
                    shown += 1;
                    egui::Frame::new()
                        .fill(theme::BG_CARD)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(card_inner_w);
                            ui.set_max_width(card_inner_w);
                            ui.horizontal(|ui| {
                                theme::badge(
                                    ui,
                                    &entry.shell,
                                    theme::ACCENT,
                                    theme::ACCENT_SOFT,
                                );
                                ui.label(
                                    RichText::new(&entry.display_time)
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                            ui.add_space(4.0);
                            theme::wrap_label(
                                ui,
                                RichText::new(&entry.command)
                                    .monospace()
                                    .size(12.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                        });
                    ui.add_space(5.0);
                    if shown >= 150 {
                        break;
                    }
                }
                if shown == 0 {
                    ui.label(
                        RichText::new("No matching commands.")
                            .size(12.5)
                            .color(theme::TEXT_MUTED),
                    );
                }
            });
    }

    fn render_memory_tab(&mut self, ui: &mut egui::Ui) {
        let mem_w = ui.available_width().max(200.0);
        ScrollArea::vertical()
            .id_salt("memory_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(mem_w);
                ui.set_max_width(mem_w);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Machine Memory").size(15.5).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::primary_button(
                            ui,
                            if self.show_add_memory { "Close" } else { "+ Add" },
                        )
                        .clicked()
                        {
                            self.show_add_memory = !self.show_add_memory;
                        }
                        if theme::ghost_button(ui, "Open memory.md").clicked() {
                            let p = self
                                .memory_store
                                .markdown_path()
                                .to_string_lossy()
                                .to_string();
                            let _ = open_path_in_file_manager(&p);
                        }
                    });
                });
                ui.add_space(8.0);

                if self.show_add_memory {
                    let inner_w = (mem_w - 28.0).max(140.0);
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        for (id, hint, field) in [
                            ("mem_title", "Title (e.g. Mic muted after sleep)", &mut self.new_mem_title),
                            ("mem_symp", "Symptom", &mut self.new_mem_symptom),
                            ("mem_cause", "Root cause", &mut self.new_mem_root_cause),
                            ("mem_sol", "Fix applied", &mut self.new_mem_solution),
                            ("mem_undo", "How to undo", &mut self.new_mem_revert),
                            ("mem_tags", "Tags", &mut self.new_mem_tags),
                        ] {
                            theme::input_frame().show(ui, |ui| {
                                theme::clean_text_edit(ui, id, field, hint, None, false);
                            });
                            ui.add_space(4.0);
                        }
                        ui.horizontal_wrapped(|ui| {
                            for cat in ["fix", "workaround", "setting", "quirk", "note"] {
                                ui.selectable_value(&mut self.new_mem_category, cat.to_string(), cat);
                            }
                        });
                        ui.add_space(6.0);
                        if theme::primary_button(ui, "Save Note").clicked()
                            && !self.new_mem_title.trim().is_empty()
                        {
                            let entry = NewMemoryEntry {
                                category: self.new_mem_category.clone(),
                                title: std::mem::take(&mut self.new_mem_title),
                                symptom: std::mem::take(&mut self.new_mem_symptom),
                                root_cause: std::mem::take(&mut self.new_mem_root_cause),
                                solution: std::mem::take(&mut self.new_mem_solution),
                                revert_hint: std::mem::take(&mut self.new_mem_revert),
                                tags: std::mem::take(&mut self.new_mem_tags),
                            };
                            if self.memory_store.add(entry).is_ok() {
                                self.show_add_memory = false;
                                self.reload_memories();
                                self.set_toast("Saved");
                            }
                        }
                    });
                    ui.add_space(8.0);
                }

                theme::input_frame().show(ui, |ui| {
                    if theme::clean_text_edit(
                        ui,
                        "mem_search_input",
                        &mut self.memory_search,
                        "Search saved fixes…",
                        None,
                        false,
                    )
                    .changed()
                    {
                        self.reload_memories();
                    }
                });
                ui.add_space(10.0);

                if self.memories.is_empty() {
                    ui.label(
                        RichText::new("No saved fixes yet.")
                            .size(13.0)
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    let mut delete_id: Option<i64> = None;
                    for m in &self.memories {
                        let inner_w = (mem_w - 28.0).max(140.0);
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_min_width(inner_w);
                            ui.set_max_width(inner_w);
                            // Clean meta top row: category + date on left, red Delete ghost on right
                            ui.horizontal(|ui| {
                                theme::badge(ui, &m.category, theme::ACCENT, theme::ACCENT_SOFT);
                                ui.label(
                                    RichText::new(&m.created_at)
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if theme::danger_ghost_button(ui, "Delete").clicked() {
                                            delete_id = Some(m.id);
                                        }
                                    },
                                );
                            });
                            ui.add_space(5.0);
                            // Title gets full width & clean wrapping (never collides with Delete!)
                            theme::wrap_label(
                                ui,
                                RichText::new(&m.title)
                                    .strong()
                                    .size(13.8)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            if !m.solution.is_empty() {
                                ui.add_space(4.0);
                                theme::wrap_label(
                                    ui,
                                    RichText::new(&m.solution)
                                        .size(12.5)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            }
                            if !m.revert_hint.is_empty() {
                                ui.add_space(4.0);
                                theme::wrap_label(
                                    ui,
                                    RichText::new(format!("Undo: {}", m.revert_hint))
                                        .size(11.5)
                                        .color(theme::AMBER),
                                );
                            }
                        });
                        ui.add_space(8.0);
                    }
                    if let Some(id) = delete_id {
                        let _ = self.memory_store.delete(id);
                        self.reload_memories();
                    }
                }

                ui.add_space(14.0);
                ui.label(RichText::new("Personal / Team Cheat Sheet").size(14.5).strong());
                ui.add_space(4.0);
                theme::input_frame().show(ui, |ui| {
                    theme::clean_text_edit(
                        ui,
                        "cheat_sheet_input",
                        &mut self.config.team_cheat_sheet,
                        "VPN, printer, custom setups…",
                        Some(3),
                        false,
                    );
                });
                ui.add_space(6.0);
                if theme::primary_button(ui, "Save Cheat Sheet").clicked()
                    && self.config.save().is_ok()
                {
                    self.session_context = None;
                    self.set_toast("Saved");
                }
            });
    }

    fn render_mypc_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let pc_w = ui.available_width().max(200.0);
        ScrollArea::vertical()
            .id_salt("mypc_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(pc_w);
                ui.set_max_width(pc_w);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("My PC").size(15.5).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::ghost_button(ui, "Refresh").clicked() {
                            let tx = self.tx.clone();
                            let repaint_ctx = ctx.clone();
                            thread::spawn(move || {
                                let fresh = MachineProfile::collect();
                                let _ = fresh.save();
                                let _ = tx.send(WorkerEvent::ProfileRefreshed(fresh));
                                repaint_ctx.request_repaint();
                            });
                        }
                        if theme::ghost_button(ui, "Copy Report")
                            .on_hover_text("Copy a redacted diagnostic bundle")
                            .clicked()
                        {
                            let raw = format!(
                                "# TierZero Diagnostic Bundle\n\n## Machine Profile\n{}\n## Live Health\nCPU {:.0}% | RAM {:.1}/{:.1} GB ({:.0}%) | Disk {:.1} GB free ({:.0}% used) | GPU: {}\n\n## Recent TierZero Commands\n{}\n",
                                self.profile.to_prompt_context(),
                                self.pulse.cpu_pct,
                                self.pulse.ram_used_gb,
                                self.pulse.ram_total_gb,
                                self.pulse.ram_pct,
                                self.pulse.disk_free_gb,
                                self.pulse.disk_used_pct,
                                self.pulse.gpu_summary,
                                self.audit_store.recent_actions_prompt_context(10)
                            );
                            let (clean, _) = redact_secrets(&raw);
                            ctx.copy_text(clean);
                            self.set_toast("Copied system report");
                        }
                    });
                });
                ui.add_space(10.0);

                let inner_w = (pc_w - 28.0).max(140.0);

                // 1. Clean OS Header Card
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&self.profile.os_name)
                                .strong()
                                .size(15.0)
                                .color(theme::TEXT_PRIMARY),
                        );
                        if self.profile.is_immutable_os {
                            theme::badge(ui, "Immutable OS", theme::TEAL, theme::GREEN_SOFT);
                        }
                    });
                    ui.add_space(2.0);
                    theme::wrap_label(
                        ui,
                        RichText::new(format!(
                            "{} · {} ({})",
                            self.profile.os_version,
                            self.profile.desktop_env,
                            self.profile.display_server
                        ))
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                    );
                    if !self.profile.device_model.is_empty() {
                        ui.add_space(2.0);
                        theme::wrap_label(
                            ui,
                            RichText::new(&self.profile.device_model)
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                    }
                });
                ui.add_space(10.0);

                // 2. Human-Readable Live Health Gauges (CleanMyMac style!)
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);
                    ui.label(RichText::new("Live Health").strong().size(14.0));
                    ui.add_space(10.0);

                    let (cpu_word, cpu_col) = if self.pulse.cpu_pct > 85.0 {
                        ("Maxed out", theme::RED)
                    } else if self.pulse.cpu_pct > 55.0 {
                        ("Working hard", theme::AMBER)
                    } else {
                        ("Relaxed", theme::GREEN)
                    };
                    theme::health_gauge(
                        ui,
                        "Processor (CPU)",
                        &format!("{:.0}% · {}", self.pulse.cpu_pct, cpu_word),
                        &format!("{} ({} threads)", self.profile.cpu_brand, self.profile.cpu_cores),
                        self.pulse.cpu_pct / 100.0,
                        cpu_col,
                    );

                    ui.add_space(12.0);

                    let (ram_word, ram_col) = if self.pulse.ram_pct > 85.0 {
                        ("Almost full", theme::RED)
                    } else if self.pulse.ram_pct > 68.0 {
                        ("Moderate", theme::AMBER)
                    } else {
                        ("Plenty free", theme::GREEN)
                    };
                    theme::health_gauge(
                        ui,
                        "Memory (RAM)",
                        &format!("{:.0}% · {}", self.pulse.ram_pct, ram_word),
                        &format!(
                            "{:.1} GB used out of {:.0} GB",
                            self.pulse.ram_used_gb, self.profile.total_ram_gb
                        ),
                        self.pulse.ram_pct / 100.0,
                        ram_col,
                    );

                    if self.pulse.gpu_short != "n/a" {
                        ui.add_space(12.0);
                        let gpu_temp: f32 = self
                            .pulse
                            .gpu_short
                            .split('°')
                            .next()
                            .and_then(|s| s.split(' ').last())
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(45.0);
                        let (gpu_word, gpu_col) = if gpu_temp > 82.0 {
                            ("Hot", theme::RED)
                        } else if gpu_temp > 68.0 {
                            ("Warm", theme::AMBER)
                        } else {
                            ("Cool", theme::TEAL)
                        };
                        theme::health_gauge(
                            ui,
                            "Graphics (GPU)",
                            &format!("{} · {}", self.pulse.gpu_short, gpu_word),
                            &self.pulse.gpu_summary,
                            (gpu_temp / 95.0).clamp(0.1, 1.0),
                            gpu_col,
                        );
                    }
                });
                ui.add_space(10.0);

                // 3. Clean Human-Labeled Storage (deduplicated!)
                let clean_disks = deduplicated_disks(&self.profile.disks);
                if !clean_disks.is_empty() {
                    theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.label(RichText::new("Storage").strong().size(14.0));
                        for (idx, d) in clean_disks.iter().enumerate() {
                            ui.add_space(if idx == 0 { 10.0 } else { 12.0 });
                            let col = if d.used_pct > 88.0 {
                                theme::RED
                            } else if d.used_pct > 75.0 {
                                theme::AMBER
                            } else {
                                theme::ACCENT
                            };
                            theme::health_gauge(
                                ui,
                                &friendly_drive_name(&d.mount),
                                &format!("{:.0} GB free", d.free_gb),
                                &format!(
                                    "{:.0}% full ({:.0} GB total) · {}",
                                    d.used_pct, d.total_gb, d.mount
                                ),
                                d.used_pct / 100.0,
                                col,
                            );
                        }
                    });
                    ui.add_space(10.0);
                }

                // 4. Collapsible Technical Specs & Tools (no clutter for non-technical users!)
                theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);
                    egui::CollapsingHeader::new(
                        RichText::new("Technical Details & Installed Tools")
                            .size(13.0)
                            .strong()
                            .color(theme::TEXT_SECONDARY),
                    )
                    .id_salt("mypc_tech_specs")
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        theme::wrap_label(
                            ui,
                            RichText::new(format!("Kernel: {}", self.profile.kernel))
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        theme::wrap_label(
                            ui,
                            RichText::new(format!("Audio: {}", self.profile.audio_stack))
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        theme::wrap_label(
                            ui,
                            RichText::new(format!("Network: {}", self.profile.network_stack))
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        if !self.profile.gpus.is_empty() {
                            theme::wrap_label(
                                ui,
                                RichText::new(format!("GPUs: {}", self.profile.gpus.join(" + ")))
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        }
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                            for pm in &self.profile.package_managers {
                                theme::badge(ui, pm, theme::TEXT_SECONDARY, theme::BG_CARD);
                            }
                        });
                    });
                });
            });
    }

    fn render_settings_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let set_w = ui.available_width().max(220.0);
        let inner_w = (set_w - 28.0).max(160.0);

        ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(set_w);
                ui.set_max_width(set_w);

                // 1. AI Models (Saved list + clean toggleable Add form)
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("AI Models ({})", self.config.models.len()))
                                .strong()
                                .size(14.5)
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.config.models.is_empty() {
                                if self.show_add_model_form {
                                    if theme::ghost_button(ui, "Close").clicked() {
                                        self.show_add_model_form = false;
                                    }
                                } else if theme::primary_button(ui, "+ Add Model").clicked() {
                                    self.show_add_model_form = true;
                                }
                            }
                        });
                    });
                    ui.add_space(8.0);

                    if self.config.models.is_empty() {
                        theme::wrap_label(
                            ui,
                            RichText::new(
                                "Connect an API key (Claude, Gemini, OpenAI, OpenRouter) or a local Ollama / LM Studio model below.",
                            )
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                        );
                    } else {
                        let mut remove_id: Option<String> = None;
                        let mut start_edit: Option<ModelEntry> = None;
                        let mut apply_edit: Option<(String, String, String, String)> = None;
                        let mut close_edit = false;

                        let snapshot = self.config.models.clone();
                        let row_inner_w = (inner_w - 24.0).max(140.0);
                        for m in &snapshot {
                            let is_editing = self.editing_model_id.as_deref() == Some(m.id.as_str());
                            egui::Frame::new()
                                .fill(theme::BG_SURFACE)
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if is_editing {
                                        theme::ACCENT
                                    } else {
                                        theme::BORDER_SUBTLE
                                    },
                                ))
                                .corner_radius(CornerRadius::same(9))
                                .inner_margin(Margin::symmetric(12, 9))
                                .show(ui, |ui| {
                                    ui.set_min_width(row_inner_w);
                                    ui.set_max_width(row_inner_w);

                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(&m.name)
                                                .strong()
                                                .size(13.5)
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        theme::badge(
                                            ui,
                                            m.provider.label(),
                                            theme::ACCENT,
                                            theme::ACCENT_SOFT,
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if theme::danger_ghost_button(ui, "Remove")
                                                    .clicked()
                                                {
                                                    remove_id = Some(m.id.clone());
                                                }
                                                if theme::ghost_button(
                                                    ui,
                                                    if is_editing { "Cancel" } else { "Edit" },
                                                )
                                                .clicked()
                                                {
                                                    if is_editing {
                                                        close_edit = true;
                                                    } else {
                                                        start_edit = Some(m.clone());
                                                    }
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(2.0);
                                    let detail = if m.is_local() {
                                        format!("{} · {}", m.model_name, m.base_url)
                                    } else {
                                        m.model_name.clone()
                                    };
                                    theme::wrap_label(
                                        ui,
                                        RichText::new(detail)
                                            .monospace()
                                            .size(11.5)
                                            .color(theme::TEXT_MUTED),
                                    );

                                    if is_editing {
                                        ui.add_space(8.0);
                                        theme::input_frame().show(ui, |ui| {
                                            theme::clean_text_edit(
                                                ui,
                                                "edit_saved_model_name",
                                                &mut self.editing_name_draft,
                                                "Display name…",
                                                None,
                                                false,
                                            );
                                        });
                                        if m.is_local() {
                                            ui.add_space(5.0);
                                            theme::input_frame().show(ui, |ui| {
                                                theme::clean_text_edit(
                                                    ui,
                                                    "edit_saved_model_url",
                                                    &mut self.editing_url_draft,
                                                    "Server URL (default)",
                                                    None,
                                                    false,
                                                );
                                            });
                                        }
                                        ui.add_space(5.0);
                                        ui.horizontal(|ui| {
                                            let w = (ui.available_width() - 72.0).max(120.0);
                                            theme::input_frame().show(ui, |ui| {
                                                ui.set_width(w - 24.0);
                                                theme::clean_text_edit(
                                                    ui,
                                                    "edit_saved_model_id",
                                                    &mut self.editing_model_draft,
                                                    "Search models or type model ID…",
                                                    None,
                                                    false,
                                                );
                                            });
                                            if theme::primary_button(ui, "Save").clicked()
                                                && !self.editing_model_draft.trim().is_empty()
                                            {
                                                apply_edit = Some((
                                                    m.id.clone(),
                                                    self.editing_name_draft.trim().to_string(),
                                                    self.editing_model_draft.trim().to_string(),
                                                    self.editing_url_draft.trim().to_string(),
                                                ));
                                            }
                                        });
                                        ui.add_space(5.0);
                                        if self.is_fetching_edit_models {
                                            ui.horizontal(|ui| {
                                                ui.spinner();
                                                ui.label(
                                                    RichText::new("Fetching catalog…")
                                                        .size(11.5)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                            });
                                        } else if !self.editing_model_choices.is_empty() {
                                            let (matches, total_matches) = filter_model_catalog(
                                                &self.editing_model_choices,
                                                &self.editing_model_draft,
                                                8,
                                            );
                                            if total_matches > matches.len() {
                                                theme::wrap_label(
                                                    ui,
                                                    RichText::new(format!(
                                                        "Showing {} of {} models — type above to filter",
                                                        matches.len(),
                                                        total_matches
                                                    ))
                                                    .size(11.0)
                                                    .color(theme::TEXT_MUTED),
                                                );
                                            }
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                                for choice in matches {
                                                    let active =
                                                        choice == self.editing_model_draft.trim();
                                                    if theme::header_pill(
                                                        ui,
                                                        &choice,
                                                        active,
                                                        theme::TEAL,
                                                        theme::GREEN_SOFT,
                                                    )
                                                    .clicked()
                                                    {
                                                        self.editing_model_draft = choice;
                                                    }
                                                }
                                            });
                                        }
                                    }
                                });
                            ui.add_space(6.0);
                        }

                        if close_edit {
                            self.editing_model_id = None;
                            self.editing_model_choices.clear();
                        }
                        if let Some(m) = start_edit {
                            self.editing_model_id = Some(m.id.clone());
                            self.editing_name_draft = m.name.clone();
                            self.editing_url_draft = m.base_url.clone();
                            self.editing_model_draft = m.model_name.clone();
                            self.editing_model_choices.clear();
                            self.is_fetching_edit_models = true;
                            let tx = self.tx.clone();
                            let rctx = ctx.clone();
                            thread::spawn(move || {
                                let list = if m.is_local() {
                                    discover_local_models(&m.base_url).models
                                } else {
                                    fetch_provider_models(m.provider, &m.api_key)
                                };
                                let _ = tx.send(WorkerEvent::EditModelsFetched(m.id, list));
                                rctx.request_repaint();
                            });
                        }
                        if let Some((id, new_name, new_model, new_url)) = apply_edit {
                            if let Some(entry) =
                                self.config.models.iter_mut().find(|x| x.id == id)
                            {
                                if !new_name.is_empty() {
                                    entry.name = new_name;
                                }
                                entry.model_name = new_model;
                                if entry.is_local() {
                                    entry.base_url = if new_url.is_empty() {
                                        "default".into()
                                    } else {
                                        new_url
                                    };
                                }
                                let _ = self.config.save();
                                self.set_toast("Model updated");
                            }
                            self.editing_model_id = None;
                            self.editing_model_choices.clear();
                        }
                        if let Some(id) = remove_id {
                            if self.editing_model_id.as_deref() == Some(id.as_str()) {
                                self.editing_model_id = None;
                            }
                            self.config.remove_model(&id);
                            let _ = self.config.save();
                            self.set_toast("Model removed");
                        }
                    }
                });

                // 2. Add Model Form (always visible if no models yet, or toggled via "+ Add Model")
                if self.show_add_model_form || self.config.models.is_empty() {
                    ui.add_space(10.0);
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Add Model")
                                    .strong()
                                    .size(14.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                theme::segmented_bar(
                                    ui,
                                    &[
                                        (AddModelTab::ApiKey, "API Key"),
                                        (AddModelTab::Local, "Local Model"),
                                    ],
                                    &mut self.add_model_tab,
                                );
                            });
                        });
                        ui.add_space(10.0);

                        match self.add_model_tab {
                            AddModelTab::ApiKey => {
                                theme::input_frame().show(ui, |ui| {
                                    theme::clean_text_edit(
                                        ui,
                                        "add_api_name",
                                        &mut self.new_api_name,
                                        "Nickname (e.g. My Claude, Gemini, OpenRouter)",
                                        None,
                                        false,
                                    );
                                });
                                ui.add_space(6.0);

                                ui.horizontal(|ui| {
                                    let w = (ui.available_width() - 62.0).max(120.0);
                                    theme::input_frame().show(ui, |ui| {
                                        ui.set_width(w - 24.0);
                                        let changed = theme::clean_text_edit(
                                            ui,
                                            "add_api_key",
                                            &mut self.new_api_key,
                                            "Paste API key (Claude, Gemini, OpenAI, OpenRouter)",
                                            None,
                                            !self.show_api_key,
                                        )
                                        .changed();
                                        if changed && !self.new_api_key.trim().is_empty() {
                                            let (prov, default_model) =
                                                detect_provider_from_key(&self.new_api_key);
                                            self.new_api_provider = prov;
                                            self.new_api_model = default_model.to_string();
                                            let trimmed = self.new_api_key.trim().to_string();
                                            if trimmed.len() >= 20
                                                && trimmed != self.last_probed_key
                                            {
                                                self.last_probed_key = trimmed.clone();
                                                self.is_fetching_remote = true;
                                                let tx = self.tx.clone();
                                                let rctx = ctx.clone();
                                                thread::spawn(move || {
                                                    let list =
                                                        fetch_provider_models(prov, &trimmed);
                                                    let _ = tx.send(
                                                        WorkerEvent::RemoteModelsFetched(list),
                                                    );
                                                    rctx.request_repaint();
                                                });
                                            }
                                        }
                                    });
                                    if theme::ghost_button(
                                        ui,
                                        if self.show_api_key { "Hide" } else { "Show" },
                                    )
                                    .clicked()
                                    {
                                        self.show_api_key = !self.show_api_key;
                                    }
                                });

                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                    for prov in [
                                        ProviderKind::Gemini,
                                        ProviderKind::Anthropic,
                                        ProviderKind::OpenAi,
                                        ProviderKind::OpenRouter,
                                    ] {
                                        if theme::header_pill(
                                            ui,
                                            prov.label(),
                                            self.new_api_provider == prov,
                                            theme::TEAL,
                                            theme::GREEN_SOFT,
                                        )
                                        .clicked()
                                        {
                                            self.new_api_provider = prov;
                                            self.new_api_model =
                                                default_model_for_provider(prov).to_string();
                                            self.fetched_remote_models.clear();
                                            let trimmed = self.new_api_key.trim().to_string();
                                            if trimmed.len() >= 20 {
                                                self.is_fetching_remote = true;
                                                let tx = self.tx.clone();
                                                let rctx = ctx.clone();
                                                thread::spawn(move || {
                                                    let list =
                                                        fetch_provider_models(prov, &trimmed);
                                                    let _ = tx.send(
                                                        WorkerEvent::RemoteModelsFetched(list),
                                                    );
                                                    rctx.request_repaint();
                                                });
                                            }
                                        }
                                    }
                                    if !self.new_api_key.trim().is_empty() {
                                        if self.is_fetching_remote {
                                            ui.spinner();
                                        } else if theme::ghost_button(ui, "Refresh models")
                                            .clicked()
                                        {
                                            let prov = self.new_api_provider;
                                            let key = self.new_api_key.trim().to_string();
                                            self.is_fetching_remote = true;
                                            let tx = self.tx.clone();
                                            let rctx = ctx.clone();
                                            thread::spawn(move || {
                                                let list = fetch_provider_models(prov, &key);
                                                let _ = tx
                                                    .send(WorkerEvent::RemoteModelsFetched(list));
                                                rctx.request_repaint();
                                            });
                                        }
                                    }
                                });

                                ui.add_space(6.0);
                                theme::input_frame().show(ui, |ui| {
                                    theme::clean_text_edit(
                                        ui,
                                        "add_api_model",
                                        &mut self.new_api_model,
                                        "Search models or enter ID (e.g. sonnet, free, deepseek)…",
                                        None,
                                        false,
                                    );
                                });

                                if !self.fetched_remote_models.is_empty() {
                                    let (matches, total_matches) = filter_model_catalog(
                                        &self.fetched_remote_models,
                                        &self.new_api_model,
                                        8,
                                    );
                                    ui.add_space(5.0);
                                    if total_matches > matches.len() {
                                        theme::wrap_label(
                                            ui,
                                            RichText::new(format!(
                                                "Showing {} of {} models — type above to filter",
                                                matches.len(),
                                                total_matches
                                            ))
                                            .size(11.0)
                                            .color(theme::TEXT_MUTED),
                                        );
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                        for m in matches {
                                            let active = m == self.new_api_model.trim();
                                            if theme::header_pill(
                                                ui,
                                                &m,
                                                active,
                                                theme::TEAL,
                                                theme::GREEN_SOFT,
                                            )
                                            .clicked()
                                            {
                                                self.new_api_model = m;
                                            }
                                        }
                                    });
                                }

                                ui.add_space(10.0);
                                if theme::primary_button(ui, "Save Model").clicked()
                                    && !self.new_api_key.trim().is_empty()
                                {
                                    let prov = self.new_api_provider;
                                    let name = if self.new_api_name.trim().is_empty() {
                                        prov.label().to_string()
                                    } else {
                                        self.new_api_name.trim().to_string()
                                    };
                                    let model_name = if self.new_api_model.trim().is_empty() {
                                        default_model_for_provider(prov).to_string()
                                    } else {
                                        self.new_api_model.trim().to_string()
                                    };
                                    let entry = ModelEntry {
                                        id: self.config.next_model_id(),
                                        name: name.clone(),
                                        provider: prov,
                                        api_key: self.new_api_key.trim().to_string(),
                                        base_url: String::new(),
                                        model_name,
                                    };
                                    self.config.models.push(entry);
                                    let _ = self.config.save();
                                    self.new_api_name.clear();
                                    self.new_api_key.clear();
                                    self.new_api_model.clear();
                                    self.fetched_remote_models.clear();
                                    self.show_add_model_form = false;
                                    self.set_toast(format!("Added {}", name));
                                }
                            }

                            AddModelTab::Local => {
                                theme::input_frame().show(ui, |ui| {
                                    theme::clean_text_edit(
                                        ui,
                                        "add_local_name",
                                        &mut self.new_local_name,
                                        "Nickname (e.g. Local Qwen, Laptop Llama)",
                                        None,
                                        false,
                                    );
                                });
                                ui.add_space(6.0);

                                ui.horizontal(|ui| {
                                    let w = (ui.available_width() - 62.0).max(120.0);
                                    theme::input_frame().show(ui, |ui| {
                                        ui.set_width(w - 24.0);
                                        theme::clean_text_edit(
                                            ui,
                                            "add_local_url",
                                            &mut self.new_local_url,
                                            "default (leave as-is for Ollama / LM Studio)",
                                            None,
                                            false,
                                        );
                                    });
                                    if !self.is_scanning_local
                                        && theme::ghost_button(ui, "Scan").clicked()
                                    {
                                        self.is_scanning_local = true;
                                        self.local_scan_status = "Scanning…".into();
                                        let url = self.new_local_url.clone();
                                        let tx = self.tx.clone();
                                        let rctx = ctx.clone();
                                        thread::spawn(move || {
                                            let res = discover_local_models(&url);
                                            let _ = tx.send(WorkerEvent::LocalScanDone(res));
                                            rctx.request_repaint();
                                        });
                                    } else if self.is_scanning_local {
                                        ui.spinner();
                                    }
                                });
                                ui.add_space(2.0);
                                theme::wrap_label(
                                    ui,
                                    RichText::new(
                                        "Leave as default unless you changed your Ollama or LM Studio port.",
                                    )
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                                );

                                if !self.local_scan_status.is_empty() {
                                    ui.add_space(4.0);
                                    theme::wrap_label(
                                        ui,
                                        RichText::new(&self.local_scan_status)
                                            .size(11.5)
                                            .color(theme::ACCENT),
                                    );
                                }

                                if !self.discovered_local_models.is_empty() {
                                    ui.add_space(5.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                        for m in self.discovered_local_models.clone() {
                                            let active = m == self.new_local_model.trim();
                                            if theme::header_pill(
                                                ui,
                                                &m,
                                                active,
                                                theme::TEAL,
                                                theme::GREEN_SOFT,
                                            )
                                            .clicked()
                                            {
                                                self.new_local_model = m;
                                            }
                                        }
                                    });
                                }

                                ui.add_space(6.0);
                                theme::input_frame().show(ui, |ui| {
                                    theme::clean_text_edit(
                                        ui,
                                        "add_local_model",
                                        &mut self.new_local_model,
                                        "Model name (e.g. qwen2.5:7b, llama3.2)",
                                        None,
                                        false,
                                    );
                                });

                                ui.add_space(10.0);
                                if theme::primary_button(ui, "Save Local Model").clicked()
                                    && !self.new_local_model.trim().is_empty()
                                {
                                    let model_name = self.new_local_model.trim().to_string();
                                    let name = if self.new_local_name.trim().is_empty() {
                                        model_name.clone()
                                    } else {
                                        self.new_local_name.trim().to_string()
                                    };
                                    let url = if self.new_local_url.trim().is_empty() {
                                        "default".into()
                                    } else {
                                        self.new_local_url.trim().to_string()
                                    };
                                    let entry = ModelEntry {
                                        id: self.config.next_model_id(),
                                        name: name.clone(),
                                        provider: ProviderKind::LocalOpenAi,
                                        api_key: String::new(),
                                        base_url: url,
                                        model_name,
                                    };
                                    self.config.models.push(entry);
                                    let _ = self.config.save();
                                    self.new_local_name.clear();
                                    self.new_local_model.clear();
                                    self.show_add_model_form = false;
                                    self.set_toast(format!("Added {}", name));
                                }
                            }
                        }
                    });
                }

                // 3. Task Routing (progressive disclosure: clean 1-liner if 1 model, pickers if 2+)
                if self.config.models.len() == 1 {
                    ui.add_space(10.0);
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.label(
                            RichText::new("Task Routing")
                                .strong()
                                .size(13.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(3.0);
                        theme::wrap_label(
                            ui,
                            RichText::new(format!(
                                "All tasks currently use {}. Add a second model (like a free local Ollama model) to split light checks from heavy fixes.",
                                self.config.models[0].name
                            ))
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                        );
                    });
                } else if self.config.models.len() >= 2 {
                    ui.add_space(10.0);
                    theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.label(RichText::new("Task Routing").strong().size(14.5));
                        ui.add_space(2.0);
                        theme::wrap_label(
                            ui,
                            RichText::new("Choose which model handles each type of job.")
                                .size(11.5)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(8.0);

                        let models_snapshot = self.config.models.clone();
                        let mut changed = false;

                        changed |= render_model_picker(
                            ui,
                            "route_ro",
                            "Quick read-only checks",
                            &mut self.config.routing.readonly_model_id,
                            &models_snapshot,
                        );
                        changed |= render_model_picker(
                            ui,
                            "route_reason",
                            "Problem solving & safe fixes",
                            &mut self.config.routing.reasoning_model_id,
                            &models_snapshot,
                        );
                        changed |= render_model_picker(
                            ui,
                            "route_irrev",
                            "Permanent change safety check",
                            &mut self.config.routing.irreversible_review_model_id,
                            &models_snapshot,
                        );
                        changed |= render_model_picker(
                            ui,
                            "route_sum",
                            "Saving fix notes to Memory",
                            &mut self.config.routing.summary_model_id,
                            &models_snapshot,
                        );

                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        if theme::setting_toggle_row(
                            ui,
                            "Auto-fallback",
                            "Switch to another saved model if the chosen one is offline",
                            &mut self.config.routing.auto_fallback,
                        ) {
                            changed = true;
                        }

                        if changed {
                            let _ = self.config.save();
                        }
                    });
                }

                ui.add_space(10.0);

                // 4. Preferences (tactile teal switches with plain-English explanations!)
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);
                    ui.label(RichText::new("Preferences").strong().size(14.5));
                    ui.add_space(10.0);

                    if theme::setting_toggle_row(
                        ui,
                        "Auto-run safe fixes",
                        "Applies undoable fixes automatically; always asks before permanent changes",
                        &mut self.config.auto_run_reversible,
                    ) {
                        let _ = self.config.save();
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if theme::setting_toggle_row(
                        ui,
                        "Technical language",
                        "Show terminal commands and technical terms upfront instead of plain English",
                        &mut self.config.technical_mode,
                    ) {
                        let _ = self.config.save();
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if theme::setting_toggle_row(
                        ui,
                        "Deep reasoning",
                        "Think carefully step-by-step before suggesting a fix",
                        &mut self.config.extended_thinking,
                    ) {
                        let _ = self.config.save();
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if theme::setting_toggle_row(
                        ui,
                        "Hide passwords & API keys",
                        "Automatically scrub private keys and passwords before sending to AI",
                        &mut self.config.redaction_enabled,
                    ) {
                        let _ = self.config.save();
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if theme::setting_toggle_row(
                        ui,
                        "Keep window on top",
                        "Float TierZero above your other windows while troubleshooting",
                        &mut self.config.always_on_top,
                    ) {
                        let level = if self.config.always_on_top {
                            egui::WindowLevel::AlwaysOnTop
                        } else {
                            egui::WindowLevel::Normal
                        };
                        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
                        let _ = self.config.save();
                    }
                });

                #[cfg(target_os = "linux")]
                {
                    ui.add_space(10.0);
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width((inner_w - 86.0).max(120.0));
                                theme::wrap_label(
                                    ui,
                                    RichText::new("App Menu Shortcut")
                                        .strong()
                                        .size(13.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                theme::wrap_label(
                                    ui,
                                    RichText::new("Pin TierZero to your GNOME apps launcher")
                                        .size(11.5)
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::ghost_button(ui, "Install").clicked() {
                                        match install_linux_desktop_entry() {
                                            Ok(_) => self.set_toast("Shortcut installed"),
                                            Err(e) => self.set_toast(e.to_string()),
                                        }
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width((inner_w - 110.0).max(120.0));
                                theme::wrap_label(
                                    ui,
                                    RichText::new("Global Wake Hotkey (Super+Alt+T)")
                                        .strong()
                                        .size(13.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                theme::wrap_label(
                                    ui,
                                    RichText::new("Pop TierZero open from anywhere on GNOME Wayland")
                                        .size(11.5)
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::ghost_button(ui, "Bind Key").clicked() {
                                        match install_gnome_wake_hotkey() {
                                            Ok(_) => self.set_toast("Bound Super+Alt+T"),
                                            Err(e) => self.set_toast(e.to_string()),
                                        }
                                    }
                                },
                            );
                        });
                    });
                }
                ui.add_space(12.0);
            });
    }
}

impl eframe::App for TierZeroApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);

        // Keyboard-first shortcuts (Raycast velocity)
        if !self.mini_mode {
            let (ctrl_k, ctrl_n, esc) = ctx.input(|i| {
                (
                    i.modifiers.command && i.key_pressed(egui::Key::K),
                    i.modifiers.command && i.key_pressed(egui::Key::N),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if ctrl_k {
                if self.tab != ActiveTab::Chat {
                    self.tab = ActiveTab::Home;
                }
                self.focus_command_bar = true;
            }
            if ctrl_n {
                self.archive_and_clear_chat(ctx);
                self.tab = ActiveTab::Chat;
                self.focus_command_bar = true;
            }
            if esc {
                if self.pending_undo_plan.is_some() {
                    self.pending_undo_plan = None;
                } else if self.editing_model_id.is_some() {
                    self.editing_model_id = None;
                }
            }
        }

        if self.mini_mode {
            self.render_mini_pill(ctx);
            return;
        }

        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .inner_margin(Margin::symmetric(16, 12))
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                self.render_header(ctx, ui);
            });

        // On the dedicated Chat tab, always dock the chat input bar at the bottom.
        if self.tab == ActiveTab::Chat {
            egui::TopBottomPanel::bottom("composer_panel")
                .frame(
                    egui::Frame::new()
                        .fill(theme::BG_SURFACE)
                        .inner_margin(Margin::symmetric(16, 12))
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
                )
                .show(ctx, |ui| {
                    self.render_command_bar(ctx, ui, false);
                });
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| match self.tab {
                ActiveTab::Home => self.render_home_tab(ctx, ui),
                ActiveTab::Chat => self.render_chat_tab(ctx, ui),
                ActiveTab::Logs => self.render_logs_tab(ctx, ui),
                ActiveTab::Memory => self.render_memory_tab(ui),
                ActiveTab::MyPc => self.render_mypc_tab(ctx, ui),
                ActiveTab::Settings => self.render_settings_tab(ctx, ui),
            });
    }
}

/// Filters a provider's model catalog by multi-word query (e.g. `"gemini free"`).
/// When the input is empty or already an exact match, shows top quick-picks cleanly.
fn filter_model_catalog(
    catalog: &[String],
    query: &str,
    max_chips: usize,
) -> (Vec<String>, usize) {
    let trimmed = query.trim().to_lowercase();
    let is_exact_match = !trimmed.is_empty()
        && catalog.iter().any(|m| m.to_lowercase() == trimmed);
    if trimmed.is_empty() || is_exact_match {
        let picks: Vec<String> = catalog.iter().take(max_chips).cloned().collect();
        return (picks, catalog.len());
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let matched: Vec<String> = catalog
        .iter()
        .filter(|m| {
            let ml = m.to_lowercase();
            tokens.iter().all(|t| ml.contains(t))
        })
        .cloned()
        .collect();
    let total = matched.len();
    (matched.into_iter().take(max_chips).collect(), total)
}

fn render_model_picker(
    ui: &mut egui::Ui,
    id_salt: &str,
    label: &str,
    selected_id: &mut String,
    models: &[ModelEntry],
) -> bool {
    let mut changed = false;
    let selected_label = models
        .iter()
        .find(|m| &m.id == selected_id)
        .map(|m| m.name.as_str())
        .unwrap_or_else(|| {
            models
                .first()
                .map(|m| m.name.as_str())
                .unwrap_or("Default")
        });

    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(theme::TEXT_SECONDARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            egui::ComboBox::from_id_salt(id_salt)
                .selected_text(selected_label)
                .width(155.0)
                .show_ui(ui, |ui| {
                    for m in models {
                        let txt = format!("{} ({})", m.name, m.provider.label());
                        if ui.selectable_value(selected_id, m.id.clone(), txt).changed() {
                            changed = true;
                        }
                    }
                });
        });
    });
    ui.add_space(4.0);
    changed
}

fn render_formatted_text(
    ui: &mut egui::Ui,
    max_w: f32,
    text: &str,
    copy_toast: &mut Option<String>,
) {
    let mut in_code = false;
    let mut code_buf = String::new();
    let mut prose_buf = String::new();
    let mut block_idx = 0usize;

    let flush_prose = |ui: &mut egui::Ui, buf: &mut String| {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            let cleaned = trimmed.replace("**", "");
            let mut job = LayoutJob::default();
            job.wrap.max_width = max_w.max(100.0);

            let plain_fmt = TextFormat {
                font_id: FontId::new(13.5, FontFamily::Proportional),
                color: theme::TEXT_PRIMARY,
                ..Default::default()
            };
            let code_fmt = TextFormat {
                font_id: FontId::new(12.0, FontFamily::Monospace),
                color: Color32::from_rgb(186, 206, 255),
                background: Color32::from_rgb(24, 29, 44),
                ..Default::default()
            };

            // Render inline `backtick` commands in crisp monospace font distinct from prose!
            // Insert soft zero-width break hints after `/` in very long paths so they wrap cleanly.
            for (i, segment) in cleaned.split('`').enumerate() {
                if segment.is_empty() {
                    continue;
                }
                if i % 2 == 1 {
                    let breakable = if segment.len() > 28 {
                        segment.replace('/', "/\u{200B}")
                    } else {
                        segment.to_string()
                    };
                    job.append(&format!(" {} ", breakable), 0.0, code_fmt.clone());
                } else {
                    let breakable = segment
                        .split(' ')
                        .map(|tok| {
                            if tok.len() > 34 && tok.contains('/') {
                                tok.replace('/', "/\u{200B}")
                            } else {
                                tok.to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    job.append(&breakable, 0.0, plain_fmt.clone());
                }
            }
            ui.add(egui::Label::new(job).wrap());
        }
        buf.clear();
    };

    let flush_code = |ui: &mut egui::Ui,
                      buf: &mut String,
                      copy_toast: &mut Option<String>,
                      idx: &mut usize| {
        if !buf.trim().is_empty() {
            let snippet = buf.trim_end().to_string();
            *idx += 1;
            ui.add_space(4.0);
            theme::command_box(
                ui,
                &format!("msg_code_{}_{}", idx, snippet.len()),
                &snippet,
                false,
                copy_toast,
            );
            ui.add_space(4.0);
        }
        buf.clear();
    };

    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if in_code {
                flush_code(ui, &mut code_buf, copy_toast, &mut block_idx);
                in_code = false;
            } else {
                flush_prose(ui, &mut prose_buf);
                in_code = true;
            }
        } else if in_code {
            code_buf.push_str(line);
            code_buf.push('\n');
        } else {
            prose_buf.push_str(line);
            prose_buf.push('\n');
        }
    }
    if in_code {
        flush_code(ui, &mut code_buf, copy_toast, &mut block_idx);
    } else {
        flush_prose(ui, &mut prose_buf);
    }
}

/// Builds a compact plain-text transcript of a finished chat for Memory distillation.
fn build_chat_transcript(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for m in messages {
        let who = if m.role == ChatRole::User {
            "User"
        } else {
            "TierZero"
        };
        let snippet: String = m.text.chars().take(600).collect();
        out.push_str(&format!("{}: {}\n", who, snippet.trim()));
        if let Some(ref act) = m.proposed_action {
            let st = m.action_status.as_deref().unwrap_or("proposed");
            out.push_str(&format!(
                "  [Action ({}): {} — `{}`]\n",
                st, act.title, act.command
            ));
        }
    }
    if out.len() > 4500 {
        out.chars().take(4500).collect()
    } else {
        out
    }
}

/// Offline / Local Mode fallback memory note when no Summary model is configured.
fn build_local_fallback_memory(transcript: &str) -> Option<NewMemoryEntry> {
    let first_user = transcript
        .lines()
        .find(|l| l.starts_with("User: "))
        .map(|l| l.trim_start_matches("User: ").trim())
        .unwrap_or("");
    let last_assistant = transcript
        .lines()
        .rev()
        .find(|l| l.starts_with("TierZero: "))
        .map(|l| l.trim_start_matches("TierZero: ").trim())
        .unwrap_or("");
    if first_user.is_empty() || last_assistant.is_empty() {
        return None;
    }
    let title: String = first_user.chars().take(72).collect();
    let solution: String = last_assistant.chars().take(260).collect();
    Some(NewMemoryEntry {
        category: "note".into(),
        title,
        symptom: first_user.to_string(),
        root_cause: String::new(),
        solution,
        revert_hint: String::new(),
        tags: "chat-memory".into(),
    })
}

/// Filters out Linux system submounts (`/etc`, `/var`, `/boot`, `/sysroot`) and deduplicates
/// shared btrfs partitions (like `/`, `/etc`, `/var`, `/var/home`) so My PC shows real drives.
fn deduplicated_disks(
    disks: &[tierzero_core::profile::DiskSummary],
) -> Vec<tierzero_core::profile::DiskSummary> {
    let mut kept: Vec<tierzero_core::profile::DiskSummary> = Vec::new();
    for d in disks {
        let m = d.mount.as_str();
        if m == "/etc"
            || m == "/var"
            || m == "/boot"
            || m == "/boot/efi"
            || m.starts_with("/sysroot")
            || m.starts_with("/ostree")
            || d.total_gb < 2.5
        {
            continue;
        }
        let already_same_volume = kept.iter().any(|existing| {
            (existing.total_gb - d.total_gb).abs() < 1.5
                && (existing.free_gb - d.free_gb).abs() < 1.5
        });
        if !already_same_volume {
            kept.push(d.clone());
        }
    }
    // Fallback if every mount got filtered out
    if kept.is_empty() && !disks.is_empty() {
        kept.push(disks[0].clone());
    }
    kept
}

/// Converts raw mount paths into plain-English drive names.
fn friendly_drive_name(mount: &str) -> String {
    match mount {
        "/" | "/var/home" | "/home" => "Main Drive".into(),
        m if m.ends_with("/games") || m.ends_with("/Games") => "Games Drive".into(),
        m if m.len() == 2 && m.ends_with(':') => format!("Drive {}", m),
        m => {
            let tail = m
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(m);
            let mut chars = tail.chars();
            match chars.next() {
                Some(first) => format!("{}{} Drive", first.to_uppercase(), chars.as_str()),
                None => m.to_string(),
            }
        }
    }
}

/// Sends a quiet native desktop notification when the passive watcher catches a real crash/spike.
fn send_os_notification(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "TierZero", "-u", "normal", title, body])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let t = title.replace('"', "\\\"");
        let b = body.replace('"', "\\\"");
        let script = format!("display notification \"{}\" with title \"{}\"", b, t);
        let _ = std::process::Command::new("osascript")
            .args(["-e", &script])
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (title, body);
    }
}

#[cfg(target_os = "linux")]
fn install_gnome_wake_hotkey() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let cmd = format!("{} --toggle", exe.display());
    let slot = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/tierzero/";

    let cur = std::process::Command::new("gsettings")
        .args([
            "get",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
        ])
        .output()?;
    let cur_str = String::from_utf8_lossy(&cur.stdout).trim().to_string();
    let new_list = if cur_str.contains(slot) {
        cur_str
    } else if cur_str == "@as []" || cur_str == "[]" || cur_str.is_empty() {
        format!("['{}']", slot)
    } else if let Some(stripped) = cur_str.strip_suffix(']') {
        format!("{}, '{}']", stripped, slot)
    } else {
        format!("['{}']", slot)
    };

    let schema = format!(
        "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:{}",
        slot
    );
    for args in [
        vec![
            "set",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
            &new_list,
        ],
        vec!["set", &schema, "name", "Wake TierZero"],
        vec!["set", &schema, "command", &cmd],
        vec!["set", &schema, "binding", "<Super><Alt>t"],
    ] {
        let st = std::process::Command::new("gsettings").args(args).status()?;
        if !st.success() {
            anyhow::bail!("gsettings not available (bind `tierzero --toggle` in your desktop shortcut settings)");
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_linux_desktop_entry() -> anyhow::Result<String> {
    let exe = std::env::current_exe()?;
    let home = tierzero_core::config::dirs_home();
    let app_dir = home.join(".local/share/applications");
    std::fs::create_dir_all(&app_dir)?;
    let desktop_file = app_dir.join("tierzero.desktop");
    let content = format!(
        "[Desktop Entry]\n\
         Name=TierZero\n\
         Comment=Lightweight desktop IT guy with persistent Machine Memory\n\
         Exec={}\n\
         Terminal=false\n\
         Type=Application\n\
         Categories=Utility;System;\n\
         StartupNotify=true\n",
        exe.display()
    );
    std::fs::write(&desktop_file, content)?;
    Ok(desktop_file.display().to_string())
}
