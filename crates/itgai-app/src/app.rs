use crate::theme;
use egui::{
    text::LayoutJob, Color32, CornerRadius, FontFamily, FontId, Margin, RichText, ScrollArea,
    Stroke, TextFormat, Vec2, ViewportCommand,
};
use itgai_core::memory::NewMemoryEntry;
use itgai_core::{
    build_initial_context_snapshot, default_model_for_provider, detect_provider_from_key,
    discover_local_models, execute_approved_action, fetch_provider_models, load_shell_history,
    open_path_in_file_manager, read_clipboard_text, redact_secrets, snapshot_files_in_command,
    AgentResponse, AppConfig, AuditStore, ChatMessage, ChatRole, ClaudeEngine, CommandLogEntry,
    ConversationSummary, CostTracker, HealthPulse, LocalDiscoveryResult, MachineProfile,
    MemoryEntry, MemoryStore, ModelEntry, NewCommandLog, PendingAction, ProviderKind, RoutingRole,
    ShellHistoryReport, UndoPlan, UndoRunReport,
};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Ask,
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
    UndoDone(Result<UndoRunReport, String>),
    ProfileRefreshed(MachineProfile),
    PulseUpdate(HealthPulse),
    LocalScanDone(LocalDiscoveryResult),
    RemoteModelsFetched(Vec<String>),
    EditModelsFetched(String, Vec<String>),
}

pub struct ItGaiApp {
    tab: ActiveTab,
    logs_subtab: LogsSubTab,
    mini_mode: bool,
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
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
}

impl ItGaiApp {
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

        let pulse_tx = tx.clone();
        let repaint_ctx = cc.egui_ctx.clone();
        thread::spawn(move || loop {
            let p = itgai_core::tools::sample_health_pulse();
            if pulse_tx.send(WorkerEvent::PulseUpdate(p)).is_err() {
                break;
            }
            repaint_ctx.request_repaint();
            thread::sleep(Duration::from_secs(12));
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

        Self {
            tab: ActiveTab::Ask,
            logs_subtab: LogsSubTab::Commands,
            mini_mode: false,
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
        self.tab = ActiveTab::Ask;
        let session_id = self.ensure_session(&trimmed);
        let _ = self
            .audit_store
            .append_message(session_id, "user", &trimmed, None, None);

        self.messages.push(ChatMessage {
            role: ChatRole::User,
            text: trimmed.clone(),
            reasoning: None,
            model_used: None,
            tool_traces: Vec::new(),
            file_matches: Vec::new(),
            proposed_action: None,
            action_status: None,
            logged_action_id: None,
            redactions_count: 0,
        });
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
                text,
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

    fn open_saved_conversation(&mut self, session_id: i64) {
        if let Ok(stored) = self.audit_store.load_conversation_messages(session_id) {
            self.current_session_id = Some(session_id);
            self.session_context = None;
            self.pending_action = None;
            self.messages = stored
                .into_iter()
                .map(|m| ChatMessage {
                    role: if m.role == "user" {
                        ChatRole::User
                    } else {
                        ChatRole::Assistant
                    },
                    text: m.text,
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
            self.tab = ActiveTab::Ask;
        }
    }

    fn poll_events(&mut self) {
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
                            self.messages.push(agent_resp.message);
                        }
                        Err(err) => {
                            self.messages.push(ChatMessage {
                                role: ChatRole::Assistant,
                                text: format!("Model error:\n\n```\n{}\n```", err),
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
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(rect.center(), 4.5, self.pulse_color());

                    ui.label(
                        RichText::new("IT gAI")
                            .strong()
                            .size(13.5)
                            .color(theme::TEXT_PRIMARY),
                    );
                    let status_text = if self.pulse.recent_error_count > 0 {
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
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new("Open")
                                .color(Color32::WHITE)
                                .strong()
                                .size(12.0),
                        )
                        .fill(theme::ACCENT)
                        .corner_radius(CornerRadius::same(7));
                        if ui.add(btn).clicked() {
                            self.toggle_mini_mode(ctx);
                        }
                    });
                });
            });
    }

    fn render_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Row 1: Brand + uniform compact controls
        ui.horizontal(|ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(rect.center(), 4.5, self.pulse_color());
            resp.on_hover_text(&self.pulse.summary);

            ui.label(
                RichText::new("IT gAI")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );

            if self.is_thinking {
                let stop_btn = egui::Button::new(
                    RichText::new("Stop").size(11.0).strong().color(theme::RED),
                )
                .fill(theme::RED_SOFT)
                .stroke(Stroke::new(1.0_f32, theme::RED))
                .corner_radius(CornerRadius::same(6))
                .min_size(Vec2::new(0.0, 22.0));
                if ui.add(stop_btn).clicked() {
                    self.stop_active_run();
                }
            } else if self.config.has_any_model() {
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

                if !self.messages.is_empty() && self.tab == ActiveTab::Ask {
                    if theme::header_pill(ui, "Home", false, theme::TEXT_PRIMARY, theme::BG_CARD)
                        .on_hover_text("Back to Workbench (Ctrl+N)")
                        .clicked()
                    {
                        self.messages.clear();
                        self.current_session_id = None;
                        self.session_context = None;
                        self.pending_action = None;
                        self.focus_command_bar = true;
                    }
                }
            });
        });

        ui.add_space(6.0);

        // Row 2: Clean flat underline nav bar
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let tabs = [
                (ActiveTab::Ask, "Home".to_string()),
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
                if theme::nav_tab(ui, &label, self.tab == t).clicked() {
                    self.tab = t;
                    match t {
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

        // Quiet single-line telemetry only when inside an active investigation (Home shows the Bento Grid)
        if self.tab == ActiveTab::Ask && !self.messages.is_empty() {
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
                    }
                    Err(e) => {
                        self.set_toast(e.to_string());
                    }
                }
            }

            let box_w = (ui.available_width() - 66.0).max(120.0);
            let input_id = if is_home_palette {
                "workbench_command_input"
            } else {
                "followup_command_input"
            };
            let placeholder = if is_home_palette {
                "What's broken or what do you need done? (Ctrl+K)"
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
                    }
                });

            if self.is_thinking {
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
            self.send_user_message(ctx, prompt);
        }
    }

    fn render_ask_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut quick_prompt: Option<String> = None;
        let mut approve_clicked = false;
        let mut cancel_clicked = false;
        let mut go_settings = false;
        let mut open_conv_id: Option<i64> = None;
        let mut quick_undo_id: Option<i64> = None;
        let mut copy_toast: Option<String> = None;

        let panel_w = ui.available_width().max(200.0);

        if self.messages.is_empty() {
            // === BEYOND-CHAT HOME WORKBENCH (Raycast Command Bar + CleanMyMac Bento Grid) ===
            ScrollArea::vertical()
                .id_salt("workbench_home_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(panel_w);
                    ui.set_max_width(panel_w);

                    ui.add_space(4.0);
                    self.render_command_bar(ctx, ui, true);

                    ui.add_space(16.0);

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
                                "Check recent crashes, errors, and anything slowing down my PC."
                                    .into(),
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
                        ui.add_space(14.0);
                        egui::Frame::new()
                            .fill(theme::BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new("LAST APPLIED FIX")
                                                .size(10.0)
                                                .strong()
                                                .color(theme::TEXT_MUTED),
                                        );
                                        ui.label(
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
                                            if can_undo && ui.small_button("Undo").clicked() {
                                                quick_undo_id = Some(last_fix.id);
                                            }
                                        },
                                    );
                                });
                            });
                    }

                    // Recent Sessions quick-resume list
                    if !self.conversations.is_empty() {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("RECENT")
                                .size(10.5)
                                .strong()
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                        for conv in self.conversations.iter().take(3) {
                            let row = egui::Button::new(
                                RichText::new(&conv.title)
                                    .size(12.5)
                                    .color(theme::TEXT_SECONDARY),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .min_size(Vec2::new(panel_w, 28.0));
                            if ui.add(row).clicked() {
                                open_conv_id = Some(conv.id);
                            }
                        }
                    }

                    // Quiet keyboard shortcut hints + model prompt
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        theme::kbd_hint(ui, "Ctrl+K");
                        ui.label(RichText::new("focus").size(11.0).color(theme::TEXT_MUTED));
                        ui.add_space(6.0);
                        theme::kbd_hint(ui, "Ctrl+N");
                        ui.label(RichText::new("new task").size(11.0).color(theme::TEXT_MUTED));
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
                });
        } else {
            // === STRUCTURED INCIDENT TIMELINE (Beyond-Chat Agentic Workbench) ===
            ScrollArea::vertical()
                .id_salt("chat_scroll")
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.set_width(panel_w);
                    ui.set_max_width(panel_w);

                    for (idx, msg) in self.messages.iter_mut().enumerate() {
                        let is_user = msg.role == ChatRole::User;
                        ui.add_space(if is_user { 14.0 } else { 8.0 });

                        if is_user {
                            // Crisp Incident Issue Header with left accent rail
                            egui::Frame::new()
                                .fill(theme::BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(9))
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_max_width((panel_w - 28.0).max(120.0));
                                    let r = ui.max_rect();
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(r.left() - 10.0, r.top() + 1.0),
                                            egui::pos2(r.left() - 10.0, r.bottom() - 1.0),
                                        ],
                                        Stroke::new(3.0_f32, theme::ACCENT),
                                    );
                                    render_formatted_text(ui, &msg.text, &mut copy_toast);
                                });
                        } else {
                            // Timeline Steps FIRST (progressive disclosure before verdict)
                            if !msg.tool_traces.is_empty() {
                                egui::Frame::new()
                                    .fill(theme::BG_SURFACE)
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        ui.set_max_width((panel_w - 20.0).max(120.0));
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
                                        .default_open(self.config.technical_mode)
                                        .show(ui, |ui| {
                                            for (t_idx, t) in msg.tool_traces.iter().enumerate() {
                                                ui.add_space(4.0);
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new("●")
                                                            .size(8.5)
                                                            .color(theme::GREEN),
                                                    );
                                                    ui.label(
                                                        RichText::new(&t.summary)
                                                            .size(12.0)
                                                            .color(theme::TEXT_PRIMARY),
                                                    );
                                                });
                                                if let Some(ref c) = t.command {
                                                    theme::command_box(
                                                        ui,
                                                        &format!("trace_cmd_{}_{}", idx, t_idx),
                                                        c,
                                                        false,
                                                        &mut copy_toast,
                                                    );
                                                }
                                                egui::Frame::new()
                                                    .fill(theme::BG_TERMINAL)
                                                    .corner_radius(CornerRadius::same(6))
                                                    .inner_margin(Margin::same(8))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(&t.raw_output)
                                                                .monospace()
                                                                .size(11.0)
                                                                .color(theme::TEXT_SECONDARY),
                                                        );
                                                    });
                                            }
                                        });
                                    });
                                ui.add_space(8.0);
                            }

                            // Calm Diagnostic Verdict
                            egui::Frame::new()
                                .inner_margin(Margin::symmetric(4, 2))
                                .show(ui, |ui| {
                                    ui.set_max_width((panel_w - 8.0).max(120.0));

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

                                    render_formatted_text(ui, &msg.text, &mut copy_toast);

                                    if !msg.text.trim().is_empty() {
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
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("Copy")
                                                                    .size(10.5)
                                                                    .color(theme::TEXT_MUTED),
                                                            )
                                                            .fill(Color32::TRANSPARENT)
                                                            .stroke(Stroke::NONE),
                                                        )
                                                        .clicked()
                                                    {
                                                        ui.ctx().copy_text(msg.text.clone());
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
                                            egui::Frame::new()
                                                .fill(theme::BG_SURFACE)
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::same(10))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(reasoning)
                                                            .size(12.0)
                                                            .color(theme::TEXT_SECONDARY),
                                                    );
                                                });
                                        });
                                    }

                                    if !msg.file_matches.is_empty() {
                                        ui.add_space(8.0);
                                        for f in &msg.file_matches {
                                            egui::Frame::new()
                                                .fill(theme::BG_CARD)
                                                .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::symmetric(12, 8))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.vertical(|ui| {
                                                            ui.label(
                                                                RichText::new(&f.name)
                                                                    .strong()
                                                                    .size(13.0)
                                                                    .color(theme::TEXT_PRIMARY),
                                                            );
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "{} · {}",
                                                                    itgai_core::tools::format_bytes(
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
                                                                if ui.button("Open").clicked() {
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

                                        egui::Frame::new()
                                            .fill(bg)
                                            .stroke(Stroke::new(
                                                if is_irreversible { 1.5_f32 } else { 1.0_f32 },
                                                border,
                                            ))
                                            .corner_radius(CornerRadius::same(10))
                                            .inner_margin(Margin::symmetric(14, 12))
                                            .show(ui, |ui| {
                                                ui.set_max_width((panel_w - 36.0).max(120.0));

                                                if is_irreversible {
                                                    egui::Frame::new()
                                                        .fill(theme::RED_SOFT)
                                                        .corner_radius(CornerRadius::same(6))
                                                        .inner_margin(Margin::symmetric(8, 4))
                                                        .show(ui, |ui| {
                                                            ui.label(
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

                                                ui.horizontal_wrapped(|ui| {
                                                    ui.label(
                                                        RichText::new(&action.title)
                                                            .strong()
                                                            .size(14.0)
                                                            .color(theme::TEXT_PRIMARY),
                                                    );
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
                                                ui.label(
                                                    RichText::new(&action.explanation)
                                                        .size(13.0)
                                                        .color(theme::TEXT_SECONDARY),
                                                );

                                                if !action.consequence_plain.trim().is_empty() {
                                                    ui.add_space(6.0);
                                                    ui.label(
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

                                                if self.config.technical_mode || is_irreversible {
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
                                                            if ui.button("Cancel").clicked() {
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

                    // Live Step Timeline while actively running
                    if self.is_thinking {
                        ui.add_space(12.0);
                        egui::Frame::new()
                            .fill(theme::BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                ui.set_max_width((panel_w - 24.0).max(120.0));
                                for done_step in &self.live_steps {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("●")
                                                .size(8.5)
                                                .color(theme::GREEN),
                                        );
                                        ui.label(
                                            RichText::new(done_step)
                                                .size(12.0)
                                                .color(theme::TEXT_MUTED),
                                        );
                                    });
                                }
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(&self.thinking_label)
                                            .size(12.5)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                });
                            });
                    }
                    ui.add_space(12.0);
                });
        }

        if let Some(t) = copy_toast {
            self.set_toast(t);
        }
        if go_settings {
            self.tab = ActiveTab::Settings;
        }
        if let Some(cid) = open_conv_id {
            self.open_saved_conversation(cid);
        }
        if let Some(uid) = quick_undo_id {
            self.tab = ActiveTab::Logs;
            self.logs_subtab = LogsSubTab::Commands;
            self.request_undo_step(uid);
        }
        if approve_clicked {
            self.approve_pending_action(ctx);
        }
        if cancel_clicked {
            self.cancel_pending_action();
        }
        if let Some(prompt) = quick_prompt {
            self.send_user_message(ctx, prompt);
        }
    }

    fn render_logs_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (sub, label) in [
                (LogsSubTab::Commands, "Commands"),
                (LogsSubTab::Conversations, "Chats"),
                (LogsSubTab::ShellHistory, "Your Terminal"),
            ] {
                if theme::header_pill(
                    ui,
                    label,
                    self.logs_subtab == sub,
                    theme::ACCENT,
                    theme::ACCENT_SOFT,
                )
                .clicked()
                {
                    self.logs_subtab = sub;
                    match sub {
                        LogsSubTab::Commands | LogsSubTab::Conversations => self.reload_logs(),
                        LogsSubTab::ShellHistory => self.reload_shell_history(),
                    }
                }
            }
        });
        ui.add_space(8.0);

        match self.logs_subtab {
            LogsSubTab::Commands => self.render_command_log_subtab(ctx, ui),
            LogsSubTab::Conversations => self.render_conversations_subtab(ui),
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
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_width(ui.available_width());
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
                                            "{} file{} backed up",
                                            entry.backups.len(),
                                            if entry.backups.len() == 1 { "" } else { "s" }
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
                                            if ui
                                                .add_enabled(
                                                    can_undo,
                                                    egui::Button::new(
                                                        RichText::new(if can_undo {
                                                            "Undo"
                                                        } else {
                                                            "Irreversible"
                                                        })
                                                        .size(11.5),
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                undo_clicked_id = Some(entry.id);
                                            }
                                        },
                                    );
                                }
                            });

                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(&entry.reason)
                                    .size(13.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("$ {}", entry.command))
                                        .monospace()
                                        .size(11.5)
                                        .color(theme::ACCENT),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Copy").clicked() {
                                            ui.ctx().copy_text(entry.command.clone());
                                        }
                                    },
                                );
                            });

                            egui::CollapsingHeader::new(
                                RichText::new(format!("Output (exit {})", entry.exit_code))
                                    .size(11.5)
                                    .color(theme::TEXT_MUTED),
                            )
                            .id_salt(format!("log_out_{}", entry.id))
                            .show(ui, |ui| {
                                egui::Frame::new()
                                    .fill(theme::BG_INPUT)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.label(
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

        if let Some(id) = undo_clicked_id {
            self.request_undo_step(id);
        }
    }

    fn render_conversations_subtab(&mut self, ui: &mut egui::Ui) {
        let mut open_id: Option<i64> = None;
        let mut delete_id: Option<i64> = None;

        ScrollArea::vertical()
            .id_salt("conv_log_scroll")
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.conversations.is_empty() {
                    ui.add_space(20.0);
                    ui.label(
                        RichText::new("No saved conversations yet.")
                            .size(13.0)
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for c in &self.conversations {
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&c.title)
                                            .strong()
                                            .size(13.5)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {} msg{}",
                                            c.updated_at,
                                            c.message_count,
                                            if c.message_count == 1 { "" } else { "s" }
                                        ))
                                        .size(11.5)
                                        .color(theme::TEXT_MUTED),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Delete").clicked() {
                                            delete_id = Some(c.id);
                                        }
                                        if ui.button("Open").clicked() {
                                            open_id = Some(c.id);
                                        }
                                    },
                                );
                            });
                        });
                        ui.add_space(6.0);
                    }
                }
            });

        if let Some(id) = open_id {
            self.open_saved_conversation(id);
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
        ui.horizontal_wrapped(|ui| {
            for (days, label) in [(1, "1d"), (3, "3d"), (7, "7d"), (30, "30d"), (0, "All")] {
                if theme::header_pill(
                    ui,
                    label,
                    self.config.shell_history_days == days,
                    theme::ACCENT,
                    theme::ACCENT_SOFT,
                )
                .clicked()
                {
                    self.config.shell_history_days = days;
                    let _ = self.config.save();
                    self.reload_shell_history();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Refresh").clicked() {
                    self.reload_shell_history();
                }
            });
        });

        ui.add_space(4.0);
        ui.label(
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
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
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
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(&entry.command)
                                    .monospace()
                                    .size(12.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                        });
                    ui.add_space(4.0);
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
        ScrollArea::vertical().id_salt("memory_scroll").show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(RichText::new("Machine Memory").size(15.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("memory.md").clicked() {
                        let p = self.memory_store.markdown_path().to_string_lossy().to_string();
                        let _ = open_path_in_file_manager(&p);
                    }
                    if ui
                        .button(if self.show_add_memory { "Close" } else { "+ Add" })
                        .clicked()
                    {
                        self.show_add_memory = !self.show_add_memory;
                    }
                });
            });
            ui.add_space(8.0);

            if self.show_add_memory {
                theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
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
                    ui.horizontal(|ui| {
                        for cat in ["fix", "workaround", "setting", "quirk", "note"] {
                            ui.selectable_value(&mut self.new_mem_category, cat.to_string(), cat);
                        }
                    });
                    ui.add_space(6.0);
                    let save = egui::Button::new(RichText::new("Save").color(Color32::WHITE).strong())
                        .fill(theme::ACCENT);
                    if ui.add(save).clicked() && !self.new_mem_title.trim().is_empty() {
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
            ui.add_space(8.0);

            if self.memories.is_empty() {
                ui.label(
                    RichText::new("No saved fixes yet.")
                        .size(13.0)
                        .color(theme::TEXT_MUTED),
                );
            } else {
                let mut delete_id: Option<i64> = None;
                for m in &self.memories {
                    theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&m.title).strong().size(13.5));
                            theme::badge(ui, &m.category, theme::ACCENT, theme::ACCENT_SOFT);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Delete").clicked() {
                                        delete_id = Some(m.id);
                                    }
                                },
                            );
                        });
                        if !m.solution.is_empty() {
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(&m.solution)
                                    .size(12.5)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        }
                        if !m.revert_hint.is_empty() {
                            ui.label(
                                RichText::new(format!("Undo: {}", m.revert_hint))
                                    .size(11.5)
                                    .color(theme::AMBER),
                            );
                        }
                    });
                    ui.add_space(6.0);
                }
                if let Some(id) = delete_id {
                    let _ = self.memory_store.delete(id);
                    self.reload_memories();
                }
            }

            ui.add_space(16.0);
            ui.label(RichText::new("Cheat Sheet").size(14.5).strong());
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
            if ui.button("Save Cheat Sheet").clicked() && self.config.save().is_ok() {
                self.session_context = None;
                self.set_toast("Saved");
            }
        });
    }

    fn render_mypc_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ScrollArea::vertical().id_salt("mypc_scroll").show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(RichText::new("My PC").size(15.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        let tx = self.tx.clone();
                        let repaint_ctx = ctx.clone();
                        thread::spawn(move || {
                            let fresh = MachineProfile::collect();
                            let _ = fresh.save();
                            let _ = tx.send(WorkerEvent::ProfileRefreshed(fresh));
                            repaint_ctx.request_repaint();
                        });
                    }
                    if ui
                        .button("Copy Report")
                        .on_hover_text("Copy a redacted system & recent-log diagnostic bundle")
                        .clicked()
                    {
                        let raw = format!(
                            "# IT gAI Diagnostic Bundle\n\n## Machine Profile\n{}\n## Live Health\nCPU {:.0}% | RAM {:.1}/{:.1} GB ({:.0}%) | Disk {:.1} GB free ({:.0}% used) | GPU: {}\n\n## Recent IT gAI Commands\n{}\n",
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
                        self.set_toast("Copied redacted system report");
                    }
                });
            });
            ui.add_space(8.0);

            theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{} {}", self.profile.os_name, self.profile.os_version))
                            .strong()
                            .size(13.5),
                    );
                    if self.profile.is_immutable_os {
                        theme::badge(ui, "IMMUTABLE", theme::GREEN, theme::GREEN_SOFT);
                    }
                });
                ui.add_space(3.0);
                ui.label(
                    RichText::new(format!(
                        "Kernel {} · {} · {}",
                        self.profile.kernel, self.profile.desktop_env, self.profile.display_server
                    ))
                    .size(12.0)
                    .color(theme::TEXT_SECONDARY),
                );
            });
            ui.add_space(8.0);

            theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Hardware & Live Health").strong().size(13.5));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "CPU: {} ({} cores) · {:.0}%",
                        self.profile.cpu_brand, self.profile.cpu_cores, self.pulse.cpu_pct
                    ))
                    .size(12.5),
                );
                ui.label(
                    RichText::new(format!(
                        "RAM: {:.1} / {:.1} GB ({:.0}%)",
                        self.pulse.ram_used_gb, self.profile.total_ram_gb, self.pulse.ram_pct
                    ))
                    .size(12.5),
                );
                ui.label(
                    RichText::new(format!("GPU: {}", self.pulse.gpu_summary))
                        .size(12.5)
                        .color(theme::ACCENT),
                );
                ui.label(
                    RichText::new(format!(
                        "Audio: {}  ·  Net: {}",
                        self.profile.audio_stack, self.profile.network_stack
                    ))
                    .size(12.0)
                    .color(theme::TEXT_SECONDARY),
                );
            });
            ui.add_space(8.0);

            if !self.profile.disks.is_empty() {
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Storage").strong().size(13.5));
                    for d in &self.profile.disks {
                        ui.add_space(5.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&d.mount).strong().size(12.5));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.0} GB free / {:.0} GB",
                                            d.free_gb, d.total_gb
                                        ))
                                        .size(11.5)
                                        .color(theme::TEXT_SECONDARY),
                                    );
                                },
                            );
                        });
                        let bar = egui::ProgressBar::new((d.used_pct / 100.0).clamp(0.0, 1.0))
                            .desired_height(5.0)
                            .fill(if d.used_pct > 85.0 {
                                theme::RED
                            } else if d.used_pct > 70.0 {
                                theme::AMBER
                            } else {
                                theme::ACCENT
                            });
                        ui.add(bar);
                    }
                });
                ui.add_space(8.0);
            }

            theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Installed Tools").strong().size(13.5));
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for pm in &self.profile.package_managers {
                        theme::badge(ui, pm, theme::TEXT_SECONDARY, theme::BG_SURFACE);
                    }
                });
            });
        });
    }

    fn render_settings_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ScrollArea::vertical()
            .id_salt("settings_scroll")
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                // 1. Saved Models List
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("Saved Models ({})", self.config.models.len()))
                            .strong()
                            .size(13.5),
                    );
                    ui.add_space(6.0);

                    if self.config.models.is_empty() {
                        ui.label(
                            RichText::new("No models added yet — add an API key or local model below.")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                    } else {
                        let mut remove_id: Option<String> = None;
                        let mut start_edit: Option<ModelEntry> = None;
                        let mut apply_edit: Option<(String, String, String, String)> = None;
                        let mut close_edit = false;

                        let snapshot = self.config.models.clone();
                        for m in &snapshot {
                            let is_editing = self.editing_model_id.as_deref() == Some(m.id.as_str());
                            egui::Frame::new()
                                .fill(theme::BG_SURFACE)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(&m.name)
                                                        .strong()
                                                        .size(13.0)
                                                        .color(theme::TEXT_PRIMARY),
                                                );
                                                theme::badge(
                                                    ui,
                                                    m.provider.label(),
                                                    theme::ACCENT,
                                                    theme::ACCENT_SOFT,
                                                );
                                            });
                                            let detail = if m.is_local() {
                                                format!("{} · {}", m.model_name, m.base_url)
                                            } else {
                                                m.model_name.clone()
                                            };
                                            ui.label(
                                                RichText::new(detail)
                                                    .size(11.5)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("Remove").clicked() {
                                                    remove_id = Some(m.id.clone());
                                                }
                                                if ui
                                                    .small_button(if is_editing {
                                                        "Close"
                                                    } else {
                                                        "Edit"
                                                    })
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

                                    if is_editing {
                                        ui.add_space(6.0);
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
                                            let w = (ui.available_width() - 62.0).max(120.0);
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
                                            let save = egui::Button::new(
                                                RichText::new("Save")
                                                    .color(Color32::WHITE)
                                                    .strong(),
                                            )
                                            .fill(theme::ACCENT);
                                            if ui.add(save).clicked()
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
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Showing {} of {} models — type above to filter",
                                                        matches.len(),
                                                        total_matches
                                                    ))
                                                    .size(10.8)
                                                    .color(theme::TEXT_MUTED),
                                                );
                                            }
                                            ui.horizontal_wrapped(|ui| {
                                                for choice in matches {
                                                    let active =
                                                        choice == self.editing_model_draft.trim();
                                                    if theme::header_pill(
                                                        ui,
                                                        &choice,
                                                        active,
                                                        theme::GREEN,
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
                            ui.add_space(4.0);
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

                ui.add_space(10.0);

                // 2. Add Model (API Key OR Local Model — supports adding many!)
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Add Model").strong().size(13.5));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::header_pill(
                                ui,
                                "Local Model",
                                self.add_model_tab == AddModelTab::Local,
                                theme::ACCENT,
                                theme::ACCENT_SOFT,
                            )
                            .clicked()
                            {
                                self.add_model_tab = AddModelTab::Local;
                            }
                            if theme::header_pill(
                                ui,
                                "API Key",
                                self.add_model_tab == AddModelTab::ApiKey,
                                theme::ACCENT,
                                theme::ACCENT_SOFT,
                            )
                            .clicked()
                            {
                                self.add_model_tab = AddModelTab::ApiKey;
                            }
                        });
                    });
                    ui.add_space(8.0);

                    match self.add_model_tab {
                        AddModelTab::ApiKey => {
                            theme::input_frame().show(ui, |ui| {
                                theme::clean_text_edit(
                                    ui,
                                    "add_api_name",
                                    &mut self.new_api_name,
                                    "Name (e.g. Free Gemini, My Claude, GPT)",
                                    None,
                                    false,
                                );
                            });
                            ui.add_space(6.0);

                            ui.horizontal(|ui| {
                                let w = (ui.available_width() - 68.0).max(120.0);
                                theme::input_frame().show(ui, |ui| {
                                    ui.set_width(w - 24.0);
                                    let changed = theme::clean_text_edit(
                                        ui,
                                        "add_api_key",
                                        &mut self.new_api_key,
                                        "Paste any API key (Claude, Gemini, OpenAI, OpenRouter)",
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
                                        if trimmed.len() >= 20 && trimmed != self.last_probed_key {
                                            self.last_probed_key = trimmed.clone();
                                            self.is_fetching_remote = true;
                                            let tx = self.tx.clone();
                                            let rctx = ctx.clone();
                                            thread::spawn(move || {
                                                let list = fetch_provider_models(prov, &trimmed);
                                                let _ = tx.send(WorkerEvent::RemoteModelsFetched(list));
                                                rctx.request_repaint();
                                            });
                                        }
                                    }
                                });
                                if ui
                                    .button(if self.show_api_key { "Hide" } else { "Show" })
                                    .clicked()
                                {
                                    self.show_api_key = !self.show_api_key;
                                }
                            });

                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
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
                                        theme::GREEN,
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
                                                let list = fetch_provider_models(prov, &trimmed);
                                                let _ = tx.send(WorkerEvent::RemoteModelsFetched(list));
                                                rctx.request_repaint();
                                            });
                                        }
                                    }
                                }
                                if !self.new_api_key.trim().is_empty() {
                                    if self.is_fetching_remote {
                                        ui.spinner();
                                    } else if ui.small_button("Detect latest").clicked() {
                                        let prov = self.new_api_provider;
                                        let key = self.new_api_key.trim().to_string();
                                        self.is_fetching_remote = true;
                                        let tx = self.tx.clone();
                                        let rctx = ctx.clone();
                                        thread::spawn(move || {
                                            let list = fetch_provider_models(prov, &key);
                                            let _ =
                                                tx.send(WorkerEvent::RemoteModelsFetched(list));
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
                                ui.add_space(4.0);
                                if total_matches > matches.len() {
                                    ui.label(
                                        RichText::new(format!(
                                            "Showing {} of {} models — type in Model box to filter",
                                            matches.len(),
                                            total_matches
                                        ))
                                        .size(10.8)
                                        .color(theme::TEXT_MUTED),
                                    );
                                }
                                ui.horizontal_wrapped(|ui| {
                                    for m in matches {
                                        let active = m == self.new_api_model.trim();
                                        if theme::header_pill(
                                            ui,
                                            &m,
                                            active,
                                            theme::GREEN,
                                            theme::GREEN_SOFT,
                                        )
                                        .clicked()
                                        {
                                            self.new_api_model = m;
                                        }
                                    }
                                });
                            }

                            ui.add_space(8.0);
                            let add_btn = egui::Button::new(
                                RichText::new("+ Add Model")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(theme::ACCENT);
                            if ui.add(add_btn).clicked() && !self.new_api_key.trim().is_empty() {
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
                                self.set_toast(format!("Added {}", name));
                            }
                        }

                        AddModelTab::Local => {
                            theme::input_frame().show(ui, |ui| {
                                theme::clean_text_edit(
                                    ui,
                                    "add_local_name",
                                    &mut self.new_local_name,
                                    "Name (e.g. Local Qwen, Laptop Llama)",
                                    None,
                                    false,
                                );
                            });
                            ui.add_space(6.0);

                            ui.horizontal(|ui| {
                                let w = (ui.available_width() - 68.0).max(120.0);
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
                                if ui
                                    .add_enabled(!self.is_scanning_local, egui::Button::new("Scan"))
                                    .clicked()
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
                                }
                            });
                            ui.label(
                                RichText::new("Leave as `default` unless you changed Ollama / LM Studio settings.")
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                            );

                            if !self.local_scan_status.is_empty() {
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new(&self.local_scan_status)
                                        .size(11.5)
                                        .color(theme::ACCENT),
                                );
                            }

                            if !self.discovered_local_models.is_empty() {
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    for m in self.discovered_local_models.clone() {
                                        if ui.small_button(&m).clicked() {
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

                            ui.add_space(8.0);
                            let add_btn = egui::Button::new(
                                RichText::new("+ Add Local Model")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(theme::ACCENT);
                            if ui.add(add_btn).clicked() && !self.new_local_model.trim().is_empty()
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
                                self.set_toast(format!("Added {}", name));
                            }
                        }
                    }
                });

                // 3. Model Routing (assign any saved model to each task role!)
                if !self.config.models.is_empty() {
                    ui.add_space(10.0);
                    theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Model Routing").strong().size(13.5));
                        ui.add_space(6.0);

                        let models_snapshot = self.config.models.clone();
                        let mut changed = false;

                        changed |= render_model_picker(
                            ui,
                            "route_ro",
                            "Read-only checks",
                            &mut self.config.routing.readonly_model_id,
                            &models_snapshot,
                        );
                        changed |= render_model_picker(
                            ui,
                            "route_reason",
                            "Reasoning & reversible fixes",
                            &mut self.config.routing.reasoning_model_id,
                            &models_snapshot,
                        );
                        changed |= render_model_picker(
                            ui,
                            "route_irrev",
                            "Irreversible safety review",
                            &mut self.config.routing.irreversible_review_model_id,
                            &models_snapshot,
                        );
                        changed |= render_model_picker(
                            ui,
                            "route_sum",
                            "Post-task memory summary",
                            &mut self.config.routing.summary_model_id,
                            &models_snapshot,
                        );

                        ui.add_space(4.0);
                        if ui
                            .checkbox(
                                &mut self.config.routing.auto_fallback,
                                "Auto-fallback if a model is offline",
                            )
                            .changed()
                        {
                            changed = true;
                        }

                        if changed {
                            let _ = self.config.save();
                        }
                    });
                }

                ui.add_space(10.0);

                // 4. Behavior & Safety
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Behavior").strong().size(13.5));
                    ui.add_space(6.0);

                    if ui
                        .checkbox(
                            &mut self.config.auto_run_reversible,
                            "Auto-run fixes except irreversible / severe actions",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(&mut self.config.technical_mode, "Technical language by default")
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(
                            &mut self.config.extended_thinking,
                            "Deep reasoning before answering",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(
                            &mut self.config.redaction_enabled,
                            "Scrub API keys & passwords automatically",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(&mut self.config.always_on_top, "Keep window on top")
                        .changed()
                    {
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
                    theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("App Menu Shortcut").strong().size(13.5));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Install").clicked() {
                                        match install_linux_desktop_entry() {
                                            Ok(_) => self.set_toast("Shortcut installed"),
                                            Err(e) => self.set_toast(e.to_string()),
                                        }
                                    }
                                },
                            );
                        });
                    });
                }
            });
    }
}

impl eframe::App for ItGaiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();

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
                self.tab = ActiveTab::Ask;
                self.focus_command_bar = true;
            }
            if ctrl_n {
                self.tab = ActiveTab::Ask;
                self.messages.clear();
                self.current_session_id = None;
                self.session_context = None;
                self.pending_action = None;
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

        // On Home Workbench the Command Palette lives prominently at top;
        // once inside an active incident, dock the follow-up bar cleanly at the bottom.
        if self.tab == ActiveTab::Ask && !self.messages.is_empty() {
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
                ActiveTab::Ask => self.render_ask_tab(ctx, ui),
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

fn render_formatted_text(ui: &mut egui::Ui, text: &str, copy_toast: &mut Option<String>) {
    let mut in_code = false;
    let mut code_buf = String::new();
    let mut prose_buf = String::new();
    let mut block_idx = 0usize;

    let flush_prose = |ui: &mut egui::Ui, buf: &mut String| {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            let cleaned = trimmed.replace("**", "");
            let mut job = LayoutJob::default();
            job.wrap.max_width = ui.available_width().max(120.0);

            let plain_fmt = TextFormat {
                font_id: FontId::new(13.5, FontFamily::Proportional),
                color: theme::TEXT_PRIMARY,
                ..Default::default()
            };
            let code_fmt = TextFormat {
                font_id: FontId::new(12.2, FontFamily::Monospace),
                color: Color32::from_rgb(186, 206, 255),
                background: Color32::from_rgb(24, 29, 44),
                ..Default::default()
            };

            // Render inline `backtick` commands in crisp monospace font distinct from prose!
            for (i, segment) in cleaned.split('`').enumerate() {
                if segment.is_empty() {
                    continue;
                }
                if i % 2 == 1 {
                    job.append(&format!(" {} ", segment), 0.0, code_fmt.clone());
                } else {
                    job.append(segment, 0.0, plain_fmt.clone());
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

#[cfg(target_os = "linux")]
fn install_linux_desktop_entry() -> anyhow::Result<String> {
    let exe = std::env::current_exe()?;
    let home = itgai_core::config::dirs_home();
    let app_dir = home.join(".local/share/applications");
    std::fs::create_dir_all(&app_dir)?;
    let desktop_file = app_dir.join("itgai.desktop");
    let content = format!(
        "[Desktop Entry]\n\
         Name=IT gAI\n\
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
