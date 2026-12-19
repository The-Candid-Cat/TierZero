use crate::theme;
use egui::{Color32, CornerRadius, RichText, ScrollArea, Stroke, TextEdit, Vec2, ViewportCommand};
use itgai_core::memory::NewMemoryEntry;
use itgai_core::{
    execute_approved_action, load_shell_history, open_path_in_file_manager, read_clipboard_text,
    redact_secrets, AgentResponse, AppConfig, AuditStore, ChatMessage, ChatRole, ClaudeEngine,
    CommandLogEntry, ConversationSummary, CostTracker, HealthPulse, MachineProfile, MemoryEntry,
    MemoryStore, ModelMode, NewCommandLog, PendingAction, ShellHistoryReport, UndoPlan,
    UndoRunReport,
};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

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

enum WorkerEvent {
    AgentDone(Result<AgentResponse, String>),
    UndoDone(Result<UndoRunReport, String>),
    ProfileRefreshed(MachineProfile),
    PulseUpdate(HealthPulse),
}

pub struct ItGaiApp {
    tab: ActiveTab,
    logs_subtab: LogsSubTab,
    mini_mode: bool,
    config: AppConfig,
    profile: MachineProfile,
    memory_store: MemoryStore,
    audit_store: AuditStore,

    // Cached lists for UI tabs
    memories: Vec<MemoryEntry>,
    memory_search: String,
    command_logs: Vec<CommandLogEntry>,
    command_log_search: String,
    conversations: Vec<ConversationSummary>,
    shell_history: ShellHistoryReport,
    shell_search: String,

    // Active cascade undo confirmation modal
    pending_undo_plan: Option<UndoPlan>,

    // Add memory form
    show_add_memory: bool,
    new_mem_title: String,
    new_mem_category: String,
    new_mem_symptom: String,
    new_mem_root_cause: String,
    new_mem_solution: String,
    new_mem_revert: String,
    new_mem_tags: String,

    // Active chat session
    current_session_id: Option<i64>,
    messages: Vec<ChatMessage>,
    input_text: String,
    pending_action: Option<PendingAction>,
    is_thinking: bool,
    thinking_label: String,
    cost: CostTracker,
    toast: Option<String>,

    // Settings UI state
    show_api_key: bool,

    // Subtle background crash/health dot (not a task manager)
    pulse: HealthPulse,

    // Worker bridge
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

        // Quiet background crash-alert check every 15s
        let pulse_tx = tx.clone();
        let repaint_ctx = cc.egui_ctx.clone();
        thread::spawn(move || loop {
            let p = itgai_core::tools::sample_health_pulse();
            if pulse_tx.send(WorkerEvent::PulseUpdate(p)).is_err() {
                break;
            }
            repaint_ctx.request_repaint();
            thread::sleep(Duration::from_secs(15));
        });

        let initial_pulse = HealthPulse {
            cpu_pct: 0.0,
            ram_used_gb: 0.0,
            ram_total_gb: profile.total_ram_gb,
            ram_pct: 0.0,
            gpu_summary: "checking…".into(),
            disk_free_gb: 0.0,
            disk_used_pct: 0.0,
            top_ram_process: String::new(),
            recent_error_count: 0,
            status: "healthy".into(),
            summary: "Ready".into(),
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
            messages: Vec::new(),
            input_text: String::new(),
            pending_action: None,
            is_thinking: false,
            thinking_label: String::new(),
            cost: CostTracker::default(),
            toast: None,
            show_api_key: false,
            pulse: initial_pulse,
            tx,
            rx,
        }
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
        self.is_thinking = true;
        self.thinking_label = if self.config.has_api_key() {
            "Checking context, inspecting terminal & reasoning…".into()
        } else {
            "Running live read-only checks…".into()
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
            let res = engine
                .ask(session_id, &trimmed, &history, &config, &profile, &memory, &audit)
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::AgentDone(res));
            repaint_ctx.request_repaint();
        });
    }

    fn approve_pending_action(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_action.take() else {
            return;
        };
        if let Some(last) = self
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.proposed_action.is_some())
        {
            last.action_status = Some("approved".into());
        }

        let session_id = self.current_session_id.unwrap_or(0);
        self.is_thinking = true;
        self.thinking_label = format!("Running: {}…", pending.action.title);

        let config = self.config.clone();
        let profile = self.profile.clone();
        let memory = self.memory_store.clone();
        let audit = self.audit_store.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        thread::spawn(move || {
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
            });
            let logged_id = logged.map(|l| l.id).unwrap_or(0);

            let engine = ClaudeEngine::new();
            let res = engine
                .continue_after_action(
                    session_id, &pending, &exec_res, logged_id, &config, &profile, &memory, &audit,
                )
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::AgentDone(res));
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
            let text = format!(
                "Cancelled \"{}\" — nothing was changed on your computer.",
                pending.action.title
            );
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
                self.toast = Some(format!("Cannot undo: {}", e));
            }
        }
    }

    fn run_undo_plan(&mut self, ctx: &egui::Context, cascade_dependents: bool) {
        let Some(plan) = self.pending_undo_plan.take() else {
            return;
        };
        self.is_thinking = true;
        self.thinking_label = format!("Undoing step #{}…", plan.target.id);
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
                WorkerEvent::PulseUpdate(p) => {
                    self.pulse = p;
                }
                WorkerEvent::ProfileRefreshed(p) => {
                    self.profile = p;
                    self.toast = Some("Machine profile refreshed.".into());
                }
                WorkerEvent::UndoDone(res) => {
                    self.is_thinking = false;
                    self.thinking_label.clear();
                    self.reload_logs();
                    match res {
                        Ok(report) => {
                            if let Some((_, err)) = report.failed_step {
                                self.toast = Some(err);
                            } else {
                                self.toast = Some(report.summary);
                            }
                        }
                        Err(e) => {
                            self.toast = Some(format!("Undo error: {}", e));
                        }
                    }
                }
                WorkerEvent::AgentDone(res) => {
                    self.is_thinking = false;
                    self.thinking_label.clear();
                    match res {
                        Ok(agent_resp) => {
                            self.cost.input_tokens += agent_resp.cost_delta.input_tokens;
                            self.cost.output_tokens += agent_resp.cost_delta.output_tokens;
                            self.cost.cache_read_tokens += agent_resp.cost_delta.cache_read_tokens;
                            self.cost.cache_write_tokens +=
                                agent_resp.cost_delta.cache_write_tokens;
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
                                self.toast = Some("Saved to Machine Memory.".into());
                            }
                            if agent_resp.logs_updated {
                                self.reload_logs();
                            }
                            self.messages.push(agent_resp.message);
                        }
                        Err(err) => {
                            self.messages.push(ChatMessage {
                                role: ChatRole::Assistant,
                                text: format!(
                                    "Hit a snag talking to Claude:\n\n`{}`\n\nCheck your API key or internet connection in Settings.",
                                    err
                                ),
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
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(300.0, 48.0)));
        } else {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(480.0, 700.0)));
        }
    }

    fn render_mini_pill(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .inner_margin(egui::Margin::symmetric(10, 8)),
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
                            "CPU {:.0}% · RAM {:.0}% · Disk {:.0}%",
                            self.pulse.cpu_pct, self.pulse.ram_pct, self.pulse.disk_used_pct
                        )
                    };
                    ui.label(
                        RichText::new(status_text)
                            .size(11.0)
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new("Ask").color(Color32::WHITE).strong().size(12.0),
                        )
                        .fill(theme::ACCENT)
                        .corner_radius(CornerRadius::same(6));
                        if ui.add(btn).clicked() {
                            self.toggle_mini_mode(ctx);
                        }
                    });
                });
            });
    }

    fn render_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(11.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(rect.center(), 4.5, self.pulse_color());
            resp.on_hover_text(&self.pulse.summary);

            ui.label(
                RichText::new("IT gAI")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );

            if self.config.has_api_key() {
                let label = if self.cost.estimated_usd > 0.0 {
                    format!("Claude · {}", self.cost.display_cents())
                } else {
                    "Claude".into()
                };
                theme::badge(ui, &label, theme::ACCENT, theme::ACCENT_SOFT);
            } else {
                theme::badge(ui, "Local Mode", theme::AMBER, theme::AMBER_SOFT);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("Mini")
                    .on_hover_text("Collapse into a tiny floating pill")
                    .clicked()
                {
                    self.toggle_mini_mode(ctx);
                }

                // 1-click Plain English / Technical toggle
                let mode_btn = egui::Button::new(
                    RichText::new(if self.config.technical_mode {
                        "Tech"
                    } else {
                        "Plain"
                    })
                    .size(11.5)
                    .strong()
                    .color(if self.config.technical_mode {
                        theme::AMBER
                    } else {
                        theme::GREEN
                    }),
                )
                .fill(if self.config.technical_mode {
                    theme::AMBER_SOFT
                } else {
                    theme::GREEN_SOFT
                });
                if ui
                    .add(mode_btn)
                    .on_hover_text(if self.config.technical_mode {
                        "Technical language is default (click to switch to Plain English)"
                    } else {
                        "Plain non-technical language is default (click to switch to Technical mode)"
                    })
                    .clicked()
                {
                    self.config.technical_mode = !self.config.technical_mode;
                    let _ = self.config.save();
                    self.toast = Some(if self.config.technical_mode {
                        "Switched default to Technical mode.".into()
                    } else {
                        "Switched default to Plain English.".into()
                    });
                }

                let pin_btn = egui::Button::new(
                    RichText::new(if self.config.always_on_top {
                        "Pinned"
                    } else {
                        "Pin"
                    })
                    .size(11.5)
                    .color(if self.config.always_on_top {
                        theme::ACCENT
                    } else {
                        theme::TEXT_SECONDARY
                    }),
                )
                .fill(if self.config.always_on_top {
                    theme::ACCENT_SOFT
                } else {
                    theme::BG_CARD
                });
                if ui
                    .add(pin_btn)
                    .on_hover_text("Keep widget floating above other windows")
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

                if !self.messages.is_empty() && self.tab == ActiveTab::Ask {
                    if ui
                        .small_button("New")
                        .on_hover_text("Start a fresh chat (current chat is saved in Logs)")
                        .clicked()
                    {
                        self.messages.clear();
                        self.current_session_id = None;
                        self.pending_action = None;
                    }
                }
            });
        });

        ui.add_space(4.0);

        // Compact live health strip (CPU · RAM · Disk · GPU)
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "CPU {:.0}%  ·  RAM {:.1}/{:.1} GB  ·  Disk {:.0}%  ·  GPU: {}",
                    self.pulse.cpu_pct,
                    self.pulse.ram_used_gb,
                    self.pulse.ram_total_gb,
                    self.pulse.disk_used_pct,
                    self.pulse.gpu_summary
                ))
                .size(11.0)
                .color(theme::TEXT_SECONDARY),
            );
            if self.pulse.recent_error_count > 0 {
                theme::badge(
                    ui,
                    &format!("{} alert(s)", self.pulse.recent_error_count),
                    theme::RED,
                    theme::RED_SOFT,
                );
            }
        });

        ui.add_space(6.0);

        // Clean navigation tabs
        ui.horizontal(|ui| {
            let tabs = [
                (ActiveTab::Ask, "Ask".to_string()),
                (ActiveTab::Logs, format!("Logs ({})", self.command_logs.len())),
                (ActiveTab::Memory, format!("Memory ({})", self.memories.len())),
                (ActiveTab::MyPc, "My PC".to_string()),
                (ActiveTab::Settings, "Settings".to_string()),
            ];
            for (t, label) in tabs {
                let selected = self.tab == t;
                let btn = egui::Button::new(
                    RichText::new(label)
                        .size(12.0)
                        .strong()
                        .color(if selected {
                            Color32::WHITE
                        } else {
                            theme::TEXT_SECONDARY
                        }),
                )
                .fill(if selected {
                    theme::ACCENT
                } else {
                    theme::BG_SURFACE
                })
                .stroke(Stroke::new(
                    1.0_f32,
                    if selected {
                        theme::ACCENT
                    } else {
                        theme::BORDER_SUBTLE
                    },
                ))
                .corner_radius(CornerRadius::same(7));

                if ui.add(btn).clicked() {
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

        if let Some(msg) = self.toast.clone() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                theme::badge(ui, &msg, theme::GREEN, theme::GREEN_SOFT);
                if ui.small_button("×").clicked() {
                    self.toast = None;
                }
            });
        }
    }

    fn render_ask_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut quick_prompt: Option<String> = None;
        let mut approve_clicked = false;
        let mut cancel_clicked = false;

        let available_h = ui.available_height();
        let input_area_h = 92.0;

        ScrollArea::vertical()
            .id_salt("chat_scroll")
            .max_height((available_h - input_area_h).max(160.0))
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                if self.messages.is_empty() {
                    ui.add_space(8.0);
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.label(
                            RichText::new("Tell me what's acting up.")
                                .size(15.5)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "I always check your {} setup, past fixes, and recent terminal context first — run read-only terminal checks automatically, reason carefully, and explain in {}.",
                                self.profile.os_name,
                                if self.config.technical_mode { "technical detail" } else { "plain English" }
                            ))
                            .size(12.2)
                            .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.profile.is_immutable_os {
                                theme::badge(ui, "Bluefin / Immutable Aware", theme::GREEN, theme::GREEN_SOFT);
                            }
                            if self.config.extended_thinking {
                                theme::badge(ui, "Deep Reasoning ON", theme::ACCENT, theme::ACCENT_SOFT);
                            }
                            theme::badge(ui, "Full Command Log + Any-Step Undo", theme::TEXT_PRIMARY, theme::BG_CARD);
                        });
                        if !self.config.has_api_key() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Running in Local Mode right now. Add your Claude API key in Settings so Claude can run any read-only terminal command directly and diagnose any snag.")
                                    .size(11.5)
                                    .color(theme::AMBER),
                            );
                        }
                    });

                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Quick asks")
                            .size(12.0)
                            .strong()
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.add_space(4.0);

                    let starters = [
                        ("What crashed recently?", "What crashed or threw errors on my computer recently?"),
                        ("Check audio & mic", "Check why my audio or microphone might be acting up."),
                        ("Check Wi-Fi & network", "Check my Wi-Fi, DNS, and network setup."),
                        ("What's eating disk space?", "What is taking up the most disk space in my home folder?"),
                        ("Find recent PDFs", "Where are my recent pdf files?"),
                    ];
                    ui.horizontal_wrapped(|ui| {
                        for (label, prompt) in starters {
                            let chip = egui::Button::new(
                                RichText::new(label).size(12.0).color(theme::TEXT_PRIMARY),
                            )
                            .fill(theme::BG_CARD)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(14));
                            if ui.add(chip).clicked() {
                                quick_prompt = Some(prompt.to_string());
                            }
                        }
                    });
                } else {
                    for (idx, msg) in self.messages.iter().enumerate() {
                        ui.add_space(4.0);
                        let is_user = msg.role == ChatRole::User;
                        let fill = if is_user {
                            theme::BG_CARD_USER
                        } else {
                            theme::BG_CARD
                        };

                        theme::card_frame(fill).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(if is_user { "You" } else { "IT gAI" })
                                        .size(11.5)
                                        .strong()
                                        .color(if is_user {
                                            theme::ACCENT
                                        } else {
                                            theme::GREEN
                                        }),
                                );
                                if let Some(ref m) = msg.model_used {
                                    ui.label(
                                        RichText::new(format!("· {}", m))
                                            .size(10.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                }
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
                                }
                            });

                            ui.add_space(4.0);
                            render_formatted_text(ui, &msg.text);

                            // Collapsible Extended Thinking / Reasoning drawer
                            if let Some(ref reasoning) = msg.reasoning {
                                ui.add_space(5.0);
                                egui::CollapsingHeader::new(
                                    RichText::new("How IT gAI reasoned this through")
                                        .size(11.0)
                                        .color(theme::ACCENT),
                                )
                                .id_salt(format!("reason_{}", idx))
                                .show(ui, |ui| {
                                    egui::Frame::new()
                                        .fill(theme::BG_INPUT)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(egui::Margin::same(7))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(reasoning)
                                                    .size(11.0)
                                                    .color(theme::TEXT_SECONDARY),
                                            );
                                        });
                                });
                            }

                            // Clickable file results
                            if !msg.file_matches.is_empty() {
                                ui.add_space(6.0);
                                for f in &msg.file_matches {
                                    egui::Frame::new()
                                        .fill(theme::BG_SURFACE)
                                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(7))
                                        .inner_margin(egui::Margin::same(7))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new(&f.name)
                                                            .strong()
                                                            .size(12.5)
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
                                                        .size(11.0)
                                                        .color(theme::TEXT_SECONDARY),
                                                    );
                                                    ui.label(
                                                        RichText::new(&f.path)
                                                            .size(10.5)
                                                            .color(theme::TEXT_SECONDARY),
                                                    );
                                                });
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if ui.small_button("Open Folder").clicked() {
                                                            let _ =
                                                                open_path_in_file_manager(&f.path);
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(3.0);
                                }
                            }

                            // Severity-calibrated Action Card (calm for reversible, red danger warning for irreversible)
                            if let Some(ref action) = msg.proposed_action {
                                ui.add_space(8.0);
                                let is_irreversible = action.reversibility == "irreversible"
                                    || action.severity == "catastrophic";
                                let border_color = if is_irreversible {
                                    theme::RED
                                } else {
                                    theme::ACCENT
                                };
                                let card_bg = if is_irreversible {
                                    Color32::from_rgb(42, 18, 22)
                                } else {
                                    theme::BG_SURFACE
                                };

                                egui::Frame::new()
                                    .fill(card_bg)
                                    .stroke(Stroke::new(
                                        if is_irreversible { 1.8_f32 } else { 1.2_f32 },
                                        border_color,
                                    ))
                                    .corner_radius(CornerRadius::same(9))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                RichText::new(&action.title)
                                                    .strong()
                                                    .size(13.0)
                                                    .color(theme::TEXT_PRIMARY),
                                            );
                                            if is_irreversible {
                                                theme::badge(
                                                    ui,
                                                    "IRREVERSIBLE — APPROVAL REQUIRED",
                                                    theme::RED,
                                                    theme::RED_SOFT,
                                                );
                                            } else {
                                                theme::badge(
                                                    ui,
                                                    "REVERSIBLE · UNDOABLE",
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

                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(&action.explanation)
                                                .size(12.2)
                                                .color(theme::TEXT_PRIMARY),
                                        );

                                        if !action.consequence_plain.trim().is_empty() {
                                            ui.add_space(5.0);
                                            egui::Frame::new()
                                                .fill(if is_irreversible {
                                                    theme::RED_SOFT
                                                } else {
                                                    theme::BG_INPUT
                                                })
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(egui::Margin::same(7))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{}{}",
                                                            if is_irreversible {
                                                                "WARNING — What happens the moment this runs: "
                                                            } else {
                                                                "Impact: "
                                                            },
                                                            action.consequence_plain
                                                        ))
                                                        .size(11.5)
                                                        .strong()
                                                        .color(if is_irreversible {
                                                            theme::RED
                                                        } else {
                                                            theme::TEXT_SECONDARY
                                                        }),
                                                    );
                                                });
                                        }

                                        // Show command upfront in Technical mode or for irreversible actions; collapsible in Plain mode
                                        if self.config.technical_mode || is_irreversible {
                                            ui.add_space(5.0);
                                            egui::Frame::new()
                                                .fill(theme::BG_INPUT)
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(egui::Margin::same(6))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(&action.command)
                                                            .monospace()
                                                            .size(11.0)
                                                            .color(theme::TEXT_PRIMARY),
                                                    );
                                                });
                                        } else {
                                            ui.add_space(4.0);
                                            egui::CollapsingHeader::new(
                                                RichText::new("See exact terminal command")
                                                    .size(11.0)
                                                    .color(theme::TEXT_SECONDARY),
                                            )
                                            .id_salt(format!("cmd_prev_{}", idx))
                                            .show(ui, |ui| {
                                                egui::Frame::new()
                                                    .fill(theme::BG_INPUT)
                                                    .corner_radius(CornerRadius::same(6))
                                                    .inner_margin(egui::Margin::same(6))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(&action.command)
                                                                .monospace()
                                                                .size(11.0)
                                                                .color(theme::TEXT_PRIMARY),
                                                        );
                                                    });
                                            });
                                        }

                                        if !action.undo_hint.is_empty() && !is_irreversible {
                                            ui.add_space(3.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "Undoable anytime: {}",
                                                    action.undo_hint
                                                ))
                                                .size(11.0)
                                                .color(theme::GREEN),
                                            );
                                        }

                                        ui.add_space(6.0);
                                        match msg.action_status.as_deref() {
                                            Some("pending") if self.pending_action.is_some() => {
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
                                                    "Executed (Logged in Logs tab)",
                                                    theme::GREEN,
                                                    theme::GREEN_SOFT,
                                                );
                                            }
                                            Some("cancelled") => {
                                                theme::badge(
                                                    ui,
                                                    "Cancelled",
                                                    theme::TEXT_SECONDARY,
                                                    theme::BG_CARD,
                                                );
                                            }
                                            _ => {}
                                        }
                                    });
                            }

                            // Collapsible terminal checks drawer
                            if !msg.tool_traces.is_empty() {
                                ui.add_space(6.0);
                                egui::CollapsingHeader::new(
                                    RichText::new(format!(
                                        "Terminal checks run ({} step{}, all logged)",
                                        msg.tool_traces.len(),
                                        if msg.tool_traces.len() == 1 { "" } else { "s" }
                                    ))
                                    .size(11.2)
                                    .color(theme::TEXT_SECONDARY),
                                )
                                .id_salt(format!("trace_{}", idx))
                                .default_open(self.config.technical_mode)
                                .show(ui, |ui| {
                                    for t in &msg.tool_traces {
                                        ui.label(
                                            RichText::new(format!("• {}", t.summary))
                                                .size(11.5)
                                                .strong()
                                                .color(theme::ACCENT),
                                        );
                                        if let Some(ref c) = t.command {
                                            ui.label(
                                                RichText::new(format!("$ {}", c))
                                                    .monospace()
                                                    .size(10.8)
                                                    .color(theme::TEXT_PRIMARY),
                                            );
                                        }
                                        egui::Frame::new()
                                            .fill(theme::BG_INPUT)
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(egui::Margin::same(6))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(&t.raw_output)
                                                        .monospace()
                                                        .size(10.5)
                                                        .color(theme::TEXT_SECONDARY),
                                                );
                                            });
                                        ui.add_space(4.0);
                                    }
                                });
                            }
                        });
                    }

                    if self.is_thinking {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(&self.thinking_label)
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        });
                    }
                }
            });

        // Input dock
        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .small_button("+ Clipboard")
                .on_hover_text("Attach copied error text (passwords/keys automatically scrubbed)")
                .clicked()
            {
                match read_clipboard_text() {
                    Ok(clip) => {
                        let (clean, count) = if self.config.redaction_enabled {
                            redact_secrets(&clip)
                        } else {
                            (clip, 0)
                        };
                        if !self.input_text.is_empty() {
                            self.input_text.push('\n');
                        }
                        self.input_text.push_str(&format!(
                            "Here's the error I copied:\n```\n{}\n```",
                            clean
                        ));
                        self.toast = Some(if count > 0 {
                            format!("Attached clipboard ({} secret(s) scrubbed).", count)
                        } else {
                            "Attached clipboard text.".into()
                        });
                    }
                    Err(e) => {
                        self.toast = Some(format!("Clipboard: {}", e));
                    }
                }
            }
            ui.label(
                RichText::new(if self.config.technical_mode {
                    "Technical replies · Secret redaction ON"
                } else {
                    "Plain English · Secret redaction ON"
                })
                .size(10.5)
                .color(theme::TEXT_SECONDARY),
            );
        });

        ui.horizontal(|ui| {
            let input_w = (ui.available_width() - 68.0).max(120.0);
            let resp = ui.add_sized(
                [input_w, 42.0],
                TextEdit::multiline(&mut self.input_text)
                    .hint_text("Describe any snag… (Enter to send)")
                    .desired_rows(2),
            );

            let enter_pressed = resp.has_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
            if enter_pressed {
                if self.input_text.ends_with('\n') {
                    self.input_text.pop();
                }
                let msg = std::mem::take(&mut self.input_text);
                quick_prompt = Some(msg);
            }

            let send_btn = egui::Button::new(RichText::new("Ask").color(Color32::WHITE).strong())
                .fill(theme::ACCENT)
                .min_size(Vec2::new(58.0, 42.0));
            if ui.add_enabled(!self.is_thinking, send_btn).clicked() {
                let msg = std::mem::take(&mut self.input_text);
                quick_prompt = Some(msg);
            }
        });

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
        // Sub-tab selector
        ui.horizontal(|ui| {
            for (sub, label) in [
                (LogsSubTab::Commands, "Command Log"),
                (LogsSubTab::Conversations, "Conversations"),
                (LogsSubTab::ShellHistory, "Your Terminal"),
            ] {
                let selected = self.logs_subtab == sub;
                let btn = egui::Button::new(
                    RichText::new(label)
                        .size(11.8)
                        .strong()
                        .color(if selected {
                            theme::ACCENT
                        } else {
                            theme::TEXT_SECONDARY
                        }),
                )
                .fill(if selected {
                    theme::ACCENT_SOFT
                } else {
                    theme::BG_SURFACE
                });
                if ui.add(btn).clicked() {
                    self.logs_subtab = sub;
                    match sub {
                        LogsSubTab::Commands | LogsSubTab::Conversations => self.reload_logs(),
                        LogsSubTab::ShellHistory => self.reload_shell_history(),
                    }
                }
            }
        });
        ui.add_space(6.0);

        match self.logs_subtab {
            LogsSubTab::Commands => self.render_command_log_subtab(ctx, ui),
            LogsSubTab::Conversations => self.render_conversations_subtab(ui),
            LogsSubTab::ShellHistory => self.render_shell_history_subtab(ui),
        }
    }

    fn render_command_log_subtab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Cascade Undo confirmation warning banner when active
        if let Some(plan) = self.pending_undo_plan.clone() {
            let has_cascade = !plan.dependent_steps.is_empty();
            let has_irreversible = !plan.irreversible_warnings.is_empty();

            egui::Frame::new()
                .fill(if has_cascade || has_irreversible {
                    Color32::from_rgb(56, 26, 24)
                } else {
                    theme::BG_SURFACE
                })
                .stroke(Stroke::new(
                    1.6_f32,
                    if has_cascade || has_irreversible {
                        theme::AMBER
                    } else {
                        theme::ACCENT
                    },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(if has_cascade {
                            format!(
                                "Warning: {} newer change(s) happened after step #{}",
                                plan.dependent_steps.len(),
                                plan.target.id
                            )
                        } else {
                            format!("Confirm Undo of Step #{}: {}", plan.target.id, plan.target.title)
                        })
                        .strong()
                        .size(13.0)
                        .color(if has_cascade {
                            theme::AMBER
                        } else {
                            theme::TEXT_PRIMARY
                        }),
                    );
                    ui.add_space(4.0);

                    if has_cascade {
                        ui.label(
                            RichText::new("To keep your computer consistent, undoing this older step should also undo every newer active change below (in reverse order):")
                                .size(11.8)
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        for dep in &plan.dependent_steps {
                            let tag = if dep.undo_command.trim().is_empty() {
                                " [NO AUTO-UNDO]"
                            } else {
                                ""
                            };
                            ui.label(
                                RichText::new(format!(
                                    "  • #{} — {} ({}){}",
                                    dep.id, dep.title, dep.created_at, tag
                                ))
                                .size(11.3)
                                .color(if tag.is_empty() {
                                    theme::TEXT_SECONDARY
                                } else {
                                    theme::RED
                                }),
                            );
                        }
                        ui.label(
                            RichText::new(format!(
                                "  • #{} — {} (target step)",
                                plan.target.id, plan.target.title
                            ))
                            .size(11.3)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                        );
                    }

                    if has_irreversible {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("One or more steps in this chain have no automatic undo command and cannot be reversed automatically.")
                                .size(11.3)
                                .strong()
                                .color(theme::RED),
                        );
                    }

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        let total = plan.dependent_steps.len() + 1;
                        let primary_label = if has_cascade {
                            format!("Undo All {} Steps (Safe Order)", total)
                        } else {
                            "Undo This Step".into()
                        };
                        let primary = egui::Button::new(
                            RichText::new(primary_label)
                                .color(Color32::WHITE)
                                .strong(),
                        )
                        .fill(theme::ACCENT);
                        if ui.add_enabled(!has_irreversible, primary).clicked() {
                            self.run_undo_plan(ctx, true);
                        }

                        if has_cascade && !plan.target.undo_command.trim().is_empty() {
                            if ui.button("Undo Only Target Step").clicked() {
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
            let changed = ui
                .add(
                    TextEdit::singleline(&mut self.command_log_search)
                        .hint_text("Filter commands, reasons, outputs…")
                        .desired_width((ui.available_width() - 68.0).max(120.0)),
                )
                .changed();
            if changed {
                self.reload_logs();
            }
            if ui.small_button("Refresh").clicked() {
                self.reload_logs();
            }
        });
        ui.add_space(6.0);

        let mut undo_clicked_id: Option<i64> = None;

        ScrollArea::vertical()
            .id_salt("cmd_log_scroll")
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.command_logs.is_empty() {
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.label(
                            RichText::new("No commands logged yet. Every read-only check, fix, and undo that IT gAI runs will be permanently logged here with timestamps and reasons.")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                    });
                } else {
                    for entry in &self.command_logs {
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("#{}", entry.id))
                                        .strong()
                                        .size(11.5)
                                        .color(theme::TEXT_SECONDARY),
                                );
                                let (k_label, k_fg, k_bg) = match entry.kind.as_str() {
                                    "action" => ("FIX", theme::AMBER, theme::AMBER_SOFT),
                                    "undo" => ("UNDO", theme::ACCENT, theme::ACCENT_SOFT),
                                    _ => ("READ-ONLY", theme::GREEN, theme::GREEN_SOFT),
                                };
                                theme::badge(ui, k_label, k_fg, k_bg);

                                if entry.kind == "action" {
                                    match entry.status.as_str() {
                                        "undone" => theme::badge(
                                            ui,
                                            "UNDONE",
                                            theme::TEXT_SECONDARY,
                                            theme::BG_SURFACE,
                                        ),
                                        "failed" => {
                                            theme::badge(ui, "FAILED", theme::RED, theme::RED_SOFT)
                                        }
                                        _ => theme::badge(
                                            ui,
                                            "ACTIVE",
                                            theme::GREEN,
                                            theme::GREEN_SOFT,
                                        ),
                                    }
                                }

                                ui.label(
                                    RichText::new(&entry.created_at)
                                        .size(10.5)
                                        .color(theme::TEXT_SECONDARY),
                                );

                                // Any-step Undo button for any active fix!
                                if entry.kind == "action" && entry.status == "active" {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let can_undo =
                                                entry.reversibility != "irreversible"
                                                    && !entry.undo_command.trim().is_empty();
                                            let btn = egui::Button::new(
                                                RichText::new(if can_undo {
                                                    "Undo"
                                                } else {
                                                    "Irreversible"
                                                })
                                                .size(11.0),
                                            );
                                            if ui.add_enabled(can_undo, btn).clicked() {
                                                undo_clicked_id = Some(entry.id);
                                            }
                                        },
                                    );
                                }
                            });

                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(&entry.reason)
                                    .size(12.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new(format!("$ {}", entry.command))
                                    .monospace()
                                    .size(10.8)
                                    .color(theme::ACCENT),
                            );
                            if let Some(ref ts) = entry.undone_at {
                                ui.label(
                                    RichText::new(format!("Undone at {}", ts))
                                        .size(10.5)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            }

                            egui::CollapsingHeader::new(
                                RichText::new(format!("Output (exit {})", entry.exit_code))
                                    .size(10.8)
                                    .color(theme::TEXT_SECONDARY),
                            )
                            .id_salt(format!("log_out_{}", entry.id))
                            .show(ui, |ui| {
                                egui::Frame::new()
                                    .fill(theme::BG_INPUT)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(egui::Margin::same(6))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(&entry.output)
                                                .monospace()
                                                .size(10.3)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                    });
                            });
                        });
                        ui.add_space(4.0);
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
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.label(
                            RichText::new("Your past conversations with IT gAI will appear here automatically.")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                    });
                } else {
                    for c in &self.conversations {
                        theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&c.title)
                                            .strong()
                                            .size(12.8)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {} message{}",
                                            c.updated_at,
                                            c.message_count,
                                            if c.message_count == 1 { "" } else { "s" }
                                        ))
                                        .size(11.0)
                                        .color(theme::TEXT_SECONDARY),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Delete").clicked() {
                                            delete_id = Some(c.id);
                                        }
                                        if ui.small_button("Open").clicked() {
                                            open_id = Some(c.id);
                                        }
                                    },
                                );
                            });
                        });
                        ui.add_space(4.0);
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
            ui.label(RichText::new("Past:").size(11.5).color(theme::TEXT_SECONDARY));
            for (days, label) in [(1, "1d"), (3, "3d"), (7, "7d"), (30, "30d"), (0, "All")] {
                let selected = self.config.shell_history_days == days;
                if ui.selectable_label(selected, label).clicked() {
                    self.config.shell_history_days = days;
                    let _ = self.config.save();
                    self.reload_shell_history();
                }
            }
            if ui.small_button("Refresh").clicked() {
                self.reload_shell_history();
            }
        });

        ui.label(
            RichText::new(&self.shell_history.note)
                .size(11.0)
                .color(theme::TEXT_SECONDARY),
        );

        ui.add_space(4.0);
        ui.add(
            TextEdit::singleline(&mut self.shell_search)
                .hint_text("Search your past terminal commands…")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(6.0);

        let filter = self.shell_search.trim().to_lowercase();
        ScrollArea::vertical()
            .id_salt("shell_hist_scroll")
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut shown = 0usize;
                for entry in &self.shell_history.entries {
                    if !filter.is_empty() && !entry.command.to_lowercase().contains(&filter) {
                        continue;
                    }
                    shown += 1;
                    egui::Frame::new()
                        .fill(theme::BG_CARD)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(egui::Margin::symmetric(8, 5))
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
                                        .size(10.5)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            });
                            ui.label(
                                RichText::new(&entry.command)
                                    .monospace()
                                    .size(11.2)
                                    .color(theme::TEXT_PRIMARY),
                            );
                        });
                    ui.add_space(3.0);
                    if shown >= 150 {
                        break;
                    }
                }
                if shown == 0 {
                    theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                        ui.label(
                            RichText::new("No matching terminal commands found.")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                    });
                }
            });
    }

    fn render_memory_tab(&mut self, ui: &mut egui::Ui) {
        ScrollArea::vertical().id_salt("memory_scroll").show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Machine Memory Ledger")
                        .size(14.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Open memory.md")
                        .on_hover_text("Open human-readable memory file folder")
                        .clicked()
                    {
                        let p = self.memory_store.markdown_path().to_string_lossy().to_string();
                        let _ = open_path_in_file_manager(&p);
                    }
                    if ui
                        .small_button(if self.show_add_memory {
                            "Close Form"
                        } else {
                            "+ Add Note"
                        })
                        .clicked()
                    {
                        self.show_add_memory = !self.show_add_memory;
                    }
                });
            });

            ui.label(
                RichText::new("Every fix, setting, and workaround saved here is automatically checked on every single ask so IT gAI never forgets what you set up last night.")
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY),
            );
            ui.add_space(6.0);

            if self.show_add_memory {
                theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                    ui.label(RichText::new("Add a fix, setting, or device quirk").strong());
                    ui.add(
                        TextEdit::singleline(&mut self.new_mem_title)
                            .hint_text("Title (e.g. USB mic muted after sleep)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Type:").size(12.0).color(theme::TEXT_SECONDARY));
                        for cat in ["fix", "workaround", "setting", "quirk", "note"] {
                            ui.selectable_value(&mut self.new_mem_category, cat.to_string(), cat);
                        }
                    });
                    ui.add(
                        TextEdit::singleline(&mut self.new_mem_symptom)
                            .hint_text("Symptom (optional)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add(
                        TextEdit::singleline(&mut self.new_mem_root_cause)
                            .hint_text("Root cause (optional)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add(
                        TextEdit::multiline(&mut self.new_mem_solution)
                            .hint_text("Exact fix / setting applied")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add(
                        TextEdit::singleline(&mut self.new_mem_revert)
                            .hint_text("How to undo (optional)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add(
                        TextEdit::singleline(&mut self.new_mem_tags)
                            .hint_text("Tags (e.g. audio, wifi, bluefin)")
                            .desired_width(f32::INFINITY),
                    );
                    if ui.button("Save to Machine Memory").clicked()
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
                            self.toast = Some("Memory entry saved.".into());
                        }
                    }
                });
                ui.add_space(6.0);
            }

            let search_changed = ui
                .add(
                    TextEdit::singleline(&mut self.memory_search)
                        .hint_text("Search past fixes & workarounds…")
                        .desired_width(f32::INFINITY),
                )
                .changed();
            if search_changed {
                self.reload_memories();
            }

            ui.add_space(6.0);

            if self.memories.is_empty() {
                theme::card_frame(theme::BG_SURFACE).show(ui, |ui| {
                    ui.label(
                        RichText::new("No memories saved yet. Whenever IT gAI fixes a snag — or you click '+ Add Note' — it will live here permanently.")
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                    );
                });
            } else {
                let mut delete_id: Option<i64> = None;
                for m in &self.memories {
                    theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&m.title)
                                    .strong()
                                    .size(13.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                            theme::badge(ui, &m.category, theme::ACCENT, theme::ACCENT_SOFT);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Delete").clicked() {
                                        delete_id = Some(m.id);
                                    }
                                    ui.label(
                                        RichText::new(&m.created_at)
                                            .size(10.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                },
                            );
                        });
                        if !m.symptom.is_empty() {
                            ui.label(
                                RichText::new(format!("Symptom: {}", m.symptom))
                                    .size(11.5)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        }
                        if !m.root_cause.is_empty() {
                            ui.label(
                                RichText::new(format!("Cause: {}", m.root_cause))
                                    .size(11.5)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        }
                        if !m.solution.is_empty() {
                            ui.label(
                                RichText::new(format!("Fix: {}", m.solution))
                                    .size(12.0)
                                    .color(theme::TEXT_PRIMARY),
                            );
                        }
                        if !m.revert_hint.is_empty() {
                            ui.label(
                                RichText::new(format!("Undo: {}", m.revert_hint))
                                    .size(11.0)
                                    .color(theme::AMBER),
                            );
                        }
                    });
                    ui.add_space(4.0);
                }
                if let Some(id) = delete_id {
                    let _ = self.memory_store.delete(id);
                    self.reload_memories();
                }
            }

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(6.0);

            ui.label(
                RichText::new("Team / Personal IT Cheat Sheet")
                    .size(13.5)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Plain-text notes about your setup or team tools (VPN, printers, quirks). Always included in IT gAI's context.")
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY),
            );
            ui.add_space(4.0);
            ui.add(
                TextEdit::multiline(&mut self.config.team_cheat_sheet)
                    .hint_text("Example:\n- VPN: Tailscale\n- Office printer: HP-Floor2\n- Dev container: distrobox 'dev'")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
            if ui.button("Save Cheat Sheet").clicked() {
                if self.config.save().is_ok() {
                    self.toast = Some("Cheat sheet saved.".into());
                }
            }
        });
    }

    fn render_mypc_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ScrollArea::vertical().id_salt("mypc_scroll").show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Living Machine Profile")
                        .size(14.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Refresh").clicked() {
                        let tx = self.tx.clone();
                        let repaint_ctx = ctx.clone();
                        thread::spawn(move || {
                            let fresh = MachineProfile::collect();
                            let _ = fresh.save();
                            let _ = tx.send(WorkerEvent::ProfileRefreshed(fresh));
                            repaint_ctx.request_repaint();
                        });
                    }
                });
            });
            ui.label(
                RichText::new("Context automatically injected into IT gAI before every question — so you never paste specs again.")
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY),
            );
            ui.add_space(6.0);

            theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Operating System").strong().size(13.0));
                    if self.profile.is_immutable_os {
                        theme::badge(ui, "IMMUTABLE OS", theme::GREEN, theme::GREEN_SOFT);
                    }
                });
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        self.profile.os_name, self.profile.os_version
                    ))
                    .size(12.5),
                );
                ui.label(
                    RichText::new(format!(
                        "Kernel {} · {} · {} ({})",
                        self.profile.kernel,
                        self.profile.arch,
                        self.profile.desktop_env,
                        self.profile.display_server
                    ))
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY),
                );
                if self.profile.is_immutable_os {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&self.profile.immutable_notes)
                            .size(11.0)
                            .color(theme::GREEN),
                    );
                }
            });
            ui.add_space(6.0);

            theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Hardware & Live Health").strong().size(13.0));
                ui.label(
                    RichText::new(format!(
                        "CPU: {} ({} cores) — {:.0}% active",
                        self.profile.cpu_brand, self.profile.cpu_cores, self.pulse.cpu_pct
                    ))
                    .size(12.0),
                );
                ui.label(
                    RichText::new(format!(
                        "RAM: {:.1} GB / {:.1} GB ({:.0}% used)",
                        self.pulse.ram_used_gb, self.profile.total_ram_gb, self.pulse.ram_pct
                    ))
                    .size(12.0),
                );
                if !self.profile.gpus.is_empty() {
                    ui.label(
                        RichText::new(format!("GPU: {}", self.profile.gpus.join(" · ")))
                            .size(11.5)
                            .color(theme::TEXT_SECONDARY),
                    );
                }
                ui.label(
                    RichText::new(format!("GPU live: {}", self.pulse.gpu_summary))
                        .size(12.0)
                        .color(theme::ACCENT),
                );
                ui.label(RichText::new(format!("Audio: {}", self.profile.audio_stack)).size(12.0));
                ui.label(
                    RichText::new(format!("Network: {}", self.profile.network_stack)).size(12.0),
                );
            });
            ui.add_space(6.0);

            if !self.profile.disks.is_empty() {
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Storage").strong().size(13.0));
                    for d in &self.profile.disks {
                        ui.add_space(3.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&d.mount).strong().size(12.0));
                            ui.label(
                                RichText::new(format!(
                                    "{:.1} GB free / {:.1} GB ({:.0}%)",
                                    d.free_gb, d.total_gb, d.used_pct
                                ))
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                            );
                        });
                        let bar = egui::ProgressBar::new((d.used_pct / 100.0).clamp(0.0, 1.0))
                            .desired_height(6.0)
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
                ui.add_space(6.0);
            }

            theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Detected Package Managers & Tools")
                        .strong()
                        .size(13.0),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for pm in &self.profile.package_managers {
                        theme::badge(ui, pm, theme::TEXT_PRIMARY, theme::BG_SURFACE);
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

                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Claude Connection (BYOK)").strong().size(13.5));
                    ui.label(
                        RichText::new("Paste an Anthropic API key (sk-ant-...) to let Claude type read-only diagnostic commands directly in your terminal, reason deeply, and explain fixes cleanly. Stored locally only.")
                            .size(11.5)
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 62.0).max(120.0);
                        ui.add_sized(
                            [w, 28.0],
                            TextEdit::singleline(&mut self.config.anthropic_api_key)
                                .password(!self.show_api_key)
                                .hint_text("sk-ant-api03-..."),
                        );
                        if ui
                            .small_button(if self.show_api_key { "Hide" } else { "Show" })
                            .clicked()
                        {
                            self.show_api_key = !self.show_api_key;
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("Model Routing").strong().size(12.0));
                    for mode in [ModelMode::Auto, ModelMode::Fast, ModelMode::Deep] {
                        ui.radio_value(&mut self.config.model_mode, mode, mode.label());
                    }
                    ui.add_space(6.0);
                    let save_btn = egui::Button::new(
                        RichText::new("Save Settings").color(Color32::WHITE).strong(),
                    )
                    .fill(theme::ACCENT);
                    if ui.add(save_btn).clicked() {
                        match self.config.save() {
                            Ok(()) => self.toast = Some("Settings saved.".into()),
                            Err(e) => self.toast = Some(format!("Save error: {}", e)),
                        }
                    }
                });

                ui.add_space(8.0);

                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Reasoning, Language & Safety").strong().size(13.5));

                    if ui
                        .checkbox(
                            &mut self.config.technical_mode,
                            "Use Technical language as default (otherwise Plain English)",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(
                            &mut self.config.extended_thinking,
                            "Deep reasoning before concluding (Claude Extended Thinking)",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(
                            &mut self.config.auto_run_reversible,
                            "Auto-run all fixes except severe / irreversible commands (every run is logged & undoable)",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(
                            &mut self.config.redaction_enabled,
                            "Auto-redact API keys, tokens & passwords before sending to Claude",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }
                    if ui
                        .checkbox(
                            &mut self.config.always_on_top,
                            "Keep widget pinned above other windows",
                        )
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

                ui.add_space(8.0);

                #[cfg(target_os = "linux")]
                theme::card_frame(theme::BG_CARD).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Desktop Integration").strong().size(13.5));
                    ui.label(
                        RichText::new("Add IT gAI to your Linux application menu so you can launch it anytime with the Super key.")
                            .size(11.5)
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.add_space(4.0);
                    if ui.button("Install Desktop App Shortcut").clicked() {
                        match install_linux_desktop_entry() {
                            Ok(path) => {
                                self.toast = Some(format!("Installed launcher: {}", path));
                            }
                            Err(e) => {
                                self.toast = Some(format!("Shortcut error: {}", e));
                            }
                        }
                    }
                });

                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Data & Logs folder: {}",
                        AppConfig::data_dir().display()
                    ))
                    .size(10.5)
                    .color(theme::TEXT_SECONDARY),
                );
            });
    }
}

impl eframe::App for ItGaiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();

        if self.mini_mode {
            self.render_mini_pill(ctx);
            return;
        }

        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                self.render_header(ctx, ui);
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_CANVAS)
                    .inner_margin(egui::Margin::symmetric(12, 10)),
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

fn render_formatted_text(ui: &mut egui::Ui, text: &str) {
    let mut in_code = false;
    let mut code_buf = String::new();
    let mut prose_buf = String::new();

    let flush_prose = |ui: &mut egui::Ui, buf: &mut String| {
        if !buf.trim().is_empty() {
            let cleaned = buf.replace("**", "");
            ui.label(
                RichText::new(cleaned.trim())
                    .size(12.5)
                    .color(theme::TEXT_PRIMARY),
            );
        }
        buf.clear();
    };

    let flush_code = |ui: &mut egui::Ui, buf: &mut String| {
        if !buf.trim().is_empty() {
            egui::Frame::new()
                .fill(theme::BG_INPUT)
                .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::same(7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(buf.trim_end())
                            .monospace()
                            .size(11.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                });
        }
        buf.clear();
    };

    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if in_code {
                flush_code(ui, &mut code_buf);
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
        flush_code(ui, &mut code_buf);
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
