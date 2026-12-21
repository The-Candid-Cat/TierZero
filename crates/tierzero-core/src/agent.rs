use crate::audit::{AuditStore, NewCommandLog};
use crate::backup::snapshot_files_in_command;
use crate::config::{AppConfig, ModelEntry, RoutingRole};
use crate::memory::{MemoryStore, NewMemoryEntry};
use crate::profile::MachineProfile;
use crate::providers::{
    call_provider, review_irreversible_action, summarize_fix_for_memory, ToolResultItem, TurnItem,
};
use crate::redact::redact_secrets;
use crate::shell_history::{load_shell_history, shell_history_prompt_context};
use crate::tools::{self, ActionExecutionResult, FileMatch, ProposedAction};
use anyhow::{anyhow, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolTrace {
    pub tool_name: String,
    pub command: Option<String>,
    pub summary: String,
    pub raw_output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
    #[serde(default)]
    pub plain_text: Option<String>,
    #[serde(default)]
    pub tech_text: Option<String>,
    pub reasoning: Option<String>,
    pub model_used: Option<String>,
    pub tool_traces: Vec<ToolTrace>,
    pub file_matches: Vec<FileMatch>,
    pub proposed_action: Option<ProposedAction>,
    pub action_status: Option<String>,
    pub logged_action_id: Option<i64>,
    pub redactions_count: usize,
}

impl ChatMessage {
    pub fn display_text(&self, technical_mode: bool) -> &str {
        if technical_mode {
            self.tech_text.as_deref().unwrap_or(&self.text)
        } else {
            self.plain_text.as_deref().unwrap_or(&self.text)
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingAction {
    pub action: ProposedAction,
    pub tool_use_id: Option<String>,
    pub model_entry: Option<ModelEntry>,
    pub turns: Vec<TurnItem>,
}

#[derive(Debug, Clone, Default)]
pub struct CostTracker {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_usd: f64,
}

impl CostTracker {
    pub fn display_cents(&self) -> String {
        if self.estimated_usd <= 0.0 {
            "$0.00".into()
        } else if self.estimated_usd < 0.01 {
            format!("{:.2}¢", self.estimated_usd * 100.0)
        } else {
            format!("${:.3}", self.estimated_usd)
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentResponse {
    pub message: ChatMessage,
    pub pending_action: Option<PendingAction>,
    pub memory_updated: bool,
    pub logs_updated: bool,
    pub cost_delta: CostTracker,
}

/// Builds the conversation-start system snapshot once (reuses cached HealthPulse so it's instant!).
pub fn build_initial_context_snapshot(
    profile: &MachineProfile,
    pulse: &tools::HealthPulse,
    memory: &MemoryStore,
    audit: &AuditStore,
    config: &AppConfig,
) -> String {
    let mut live_context = String::new();
    live_context.push_str("## 1. LIVING MACHINE PROFILE & SNAPSHOT\n");
    live_context.push_str(&profile.to_prompt_context());
    live_context.push_str(&format!(
        "- Live health: CPU {:.0}% | RAM {:.1}/{:.1} GB ({:.0}%) | GPU: {} | Disk: {:.1} GB free ({:.0}% used) | Recent critical errors (15m): {}\n",
        pulse.cpu_pct,
        pulse.ram_used_gb,
        pulse.ram_total_gb,
        pulse.ram_pct,
        pulse.gpu_summary,
        pulse.disk_free_gb,
        pulse.disk_used_pct,
        pulse.recent_error_count
    ));
    live_context.push_str("\n## 2. MACHINE MEMORY LEDGER (latest 12; use search_memory for older)\n");
    live_context.push_str(&memory.to_prompt_context(12));
    live_context.push_str("\n## 3. RECENT TIERZERO COMMAND & ACTION LOG (latest 8)\n");
    live_context.push_str(&audit.recent_actions_prompt_context(8));
    live_context.push_str("\n## 4. USER'S RECENT TERMINAL HISTORY (Redacted, latest 8)\n");
    live_context.push_str(&shell_history_prompt_context(8, config.redaction_enabled));
    if !config.team_cheat_sheet.trim().is_empty() {
        live_context.push_str("\n## 5. CHEAT SHEET\n");
        live_context.push_str(config.team_cheat_sheet.trim());
        live_context.push('\n');
    }
    live_context
}

pub struct AgentEngine {
    client: Client,
}

impl Default for AgentEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentEngine {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }

    fn classify_role(prompt: &str) -> RoutingRole {
        let lower = prompt.to_lowercase();

        // Pure recall / memory / past-chat questions ("what were the storage fixes we found last time?")
        // should go straight to the fast Read-Only model unless the user is also asking to run a change now.
        let is_recall_question = [
            "last time",
            "earlier",
            "previously",
            "remember",
            "remind me",
            "what were",
            "what did we",
            "what fixes did",
            "what was the",
            "did we ",
            "have we ",
            "past fix",
            "our discussion",
            "our chat",
            "we talked about",
            "we found",
        ]
        .iter()
        .any(|kw| lower.contains(kw));

        let wants_immediate_action = [
            "clear ",
            "delete",
            "remove",
            "uninstall",
            "install",
            "restart",
            "apply",
            "undo",
            "revert",
            "run ",
            "do it",
            "fix ",
            "fix it",
            "fix this",
            "clean it",
            "clean them",
            "enable",
            "disable",
            "turn on",
            "turn off",
        ]
        .iter()
        .any(|kw| lower.contains(kw));

        if is_recall_question && !wants_immediate_action {
            return RoutingRole::ReadOnly;
        }

        let wants_fix_or_deep = [
            // Actions & troubleshooting intent
            "fix",
            "solve",
            "repair",
            "troubleshoot",
            "diagnose",
            "investigate",
            "why",
            "how do i",
            "how to",
            "how can",
            "plan",
            "should i",
            "help",
            "restart",
            "install",
            "uninstall",
            "remove",
            "delete",
            "clean",
            "clear",
            "free up",
            "add ",
            "change ",
            "set ",
            "configure",
            "enable",
            "disable",
            "turn on",
            "turn off",
            "switch",
            "apply",
            "undo",
            "revert",
            // Failure & performance symptoms
            "crash",
            "froze",
            "freeze",
            "stuck",
            "hang",
            "broken",
            "not working",
            "doesn't",
            "doesnt",
            "won't",
            "wont",
            "can't",
            "cant",
            "cannot",
            "error",
            "fail",
            "issue",
            "problem",
            "bug",
            "wrong",
            "weird",
            "slow",
            "lag",
            "stutter",
            "high cpu",
            "high ram",
            "leak",
            "permission",
            "denied",
            // Hardware, power, audio, network & OS subsystems
            "battery",
            "drain",
            "hot",
            "heat",
            "overheat",
            "temp",
            "fan",
            "loud",
            "gpu",
            "nvidia",
            "amd",
            "graphics",
            "display",
            "monitor",
            "screen",
            "flicker",
            "brightness",
            "backlight",
            "keyboard",
            "mouse",
            "touchpad",
            "mic",
            "audio",
            "sound",
            "speaker",
            "headphone",
            "wifi",
            "wi-fi",
            "network",
            "internet",
            "vpn",
            "bluetooth",
            "sleep",
            "suspend",
            "wake",
            "hibernate",
            "boot",
            "startup",
            "shutdown",
            "update",
            "upgrade",
            "usb",
            "mount",
            "drive",
            "nvme",
            "ssd",
            "docker",
            "flatpak",
            "steam",
            "fps",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        if wants_fix_or_deep {
            RoutingRole::ReasoningAndFixes
        } else {
            RoutingRole::ReadOnly
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ask(
        &self,
        session_id: i64,
        user_input: &str,
        history: &[ChatMessage],
        session_context: &str,
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
        on_progress: &dyn Fn(String),
    ) -> Result<AgentResponse> {
        if !config.has_any_model() {
            on_progress("Running local diagnostic check…".into());
            return Ok(self.run_local_mode(session_id, user_input, profile, memory, audit, config));
        }

        let role = Self::classify_role(user_input);
        let primary = config
            .resolve_model(role)
            .cloned()
            .ok_or_else(|| anyhow!("No AI model configured."))?;

        let recent: Vec<&ChatMessage> = history.iter().rev().take(8).rev().collect();
        let total_recent = recent.len();
        let mut turns: Vec<TurnItem> = Vec::new();
        for (i, msg) in recent.iter().enumerate() {
            if msg.text.trim().is_empty() && msg.tool_traces.is_empty() {
                continue;
            }
            match msg.role {
                ChatRole::User => turns.push(TurnItem::UserText(msg.text.clone())),
                ChatRole::Assistant => {
                    let mut assistant_text = msg
                        .tech_text
                        .clone()
                        .unwrap_or_else(|| msg.text.clone());

                    // Preserve terminal check outputs from the last 3 messages so follow-up questions
                    // answer INSTANTLY from what we already ran instead of re-running slow commands!
                    let is_recent_turn = total_recent.saturating_sub(i) <= 4;
                    if is_recent_turn && !msg.tool_traces.is_empty() {
                        let mut digest = String::from("\n\n[Prior terminal outputs already collected in this turn]:");
                        let mut budget: usize = 2800;
                        for tr in &msg.tool_traces {
                            if budget == 0 {
                                break;
                            }
                            let cmd_label = tr
                                .command
                                .as_deref()
                                .unwrap_or(tr.tool_name.as_str());
                            let cap = budget.min(1100);
                            let out_snip: String = tr.raw_output.trim().chars().take(cap).collect();
                            budget = budget.saturating_sub(out_snip.len());
                            digest.push_str(&format!("\n$ {}\n{}", cmd_label, out_snip));
                        }
                        assistant_text.push_str(&digest);
                    }

                    turns.push(TurnItem::Assistant {
                        text: assistant_text,
                        reasoning: None,
                        tool_calls: Vec::new(),
                        raw_anthropic_content: None,
                    });
                }
            }
        }

        let (clean_input, mut redactions) = if config.redaction_enabled {
            redact_secrets(user_input)
        } else {
            (user_input.to_string(), 0)
        };
        turns.push(TurnItem::UserText(clean_input));

        let mut candidates = vec![primary];
        if config.routing.auto_fallback {
            for m in &config.models {
                if !candidates.iter().any(|c| c.id == m.id) {
                    candidates.push(m.clone());
                }
            }
        }

        let use_thinking = config.extended_thinking && role == RoutingRole::ReasoningAndFixes;
        let mut last_err = String::new();
        for model in candidates {
            on_progress(format!("Thinking ({})…", model.name));
            match self.run_agent_loop(
                session_id,
                &model,
                turns.clone(),
                session_context,
                config,
                use_thinking,
                profile,
                memory,
                audit,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                &mut redactions,
                false,
                false,
                on_progress,
            ) {
                Ok(resp) => return Ok(resp),
                Err(e) => {
                    last_err = format!("{} failed: {}", model.name, e);
                }
            }
        }

        Err(anyhow!("{}", last_err))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn continue_after_action(
        &self,
        session_id: i64,
        pending: &PendingAction,
        result: &ActionExecutionResult,
        logged_action_id: i64,
        session_context: &str,
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
        on_progress: &dyn Fn(String),
    ) -> Result<AgentResponse> {
        let (clean_out, mut redactions) = if config.redaction_enabled {
            redact_secrets(&result.output)
        } else {
            (result.output.clone(), 0)
        };

        let mut memory_updated = false;
        if result.success {
            if let Some(sum_model) = config.resolve_model(RoutingRole::Summary) {
                on_progress(format!("Updating Machine Memory ({})…", sum_model.name));
                if let Some(entry) =
                    summarize_fix_for_memory(&self.client, sum_model, &pending.action, &clean_out)
                {
                    if memory.add(entry).is_ok() {
                        memory_updated = true;
                    }
                }
            }
        }

        let Some(ref model) = pending.model_entry else {
            let plain_line = if result.success {
                format!("Done — {} finished.", pending.action.title)
            } else {
                format!(
                    "{} didn't succeed. Open the details drawer below to see why.",
                    pending.action.title
                )
            };
            let tech_line = if result.success {
                format!(
                    "Action #{} (`{}`) exited 0 ({}).",
                    logged_action_id, pending.action.command, pending.action.title
                )
            } else {
                format!(
                    "Action #{} (`{}`) failed with exit code {}.",
                    logged_action_id, pending.action.command, result.exit_code
                )
            };
            return Ok(AgentResponse {
                message: ChatMessage {
                    role: ChatRole::Assistant,
                    text: if config.technical_mode {
                        tech_line.clone()
                    } else {
                        plain_line.clone()
                    },
                    plain_text: Some(plain_line),
                    tech_text: Some(tech_line),
                    reasoning: None,
                    model_used: Some("Local Mode".into()),
                    tool_traces: vec![ToolTrace {
                        tool_name: "approved_action".into(),
                        command: Some(pending.action.command.clone()),
                        summary: format!("Ran action #{}", logged_action_id),
                        raw_output: clean_out,
                    }],
                    file_matches: Vec::new(),
                    proposed_action: None,
                    action_status: None,
                    logged_action_id: Some(logged_action_id),
                    redactions_count: redactions,
                },
                pending_action: None,
                memory_updated,
                logs_updated: true,
                cost_delta: CostTracker::default(),
            });
        };

        let mut turns = pending.turns.clone();
        let tool_use_id = pending.tool_use_id.clone().unwrap_or_default();
        turns.push(TurnItem::ToolResults(vec![ToolResultItem {
            call_id: tool_use_id,
            tool_name: "propose_action".into(),
            output: format!(
                "User approved and executed action #{}.\nExit code: {}\nSuccess: {}\nOutput:\n{}\n\nIf the effect isn't already obvious from this output, run one quick read-only check to verify the fix worked before your final reply.",
                logged_action_id, result.exit_code, result.success, clean_out
            ),
        }]));

        self.run_agent_loop(
            session_id,
            model,
            turns,
            session_context,
            config,
            config.extended_thinking,
            profile,
            memory,
            audit,
            vec![ToolTrace {
                tool_name: "approved_action".into(),
                command: Some(pending.action.command.clone()),
                summary: format!("Executed #{}: {}", logged_action_id, pending.action.title),
                raw_output: clean_out,
            }],
            Vec::new(),
            Vec::new(),
            &mut redactions,
            memory_updated,
            true,
            on_progress,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_agent_loop(
        &self,
        session_id: i64,
        model: &ModelEntry,
        mut turns: Vec<TurnItem>,
        session_context: &str,
        config: &AppConfig,
        use_thinking: bool,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
        mut traces: Vec<ToolTrace>,
        mut file_matches: Vec<FileMatch>,
        mut reasoning_parts: Vec<String>,
        redactions: &mut usize,
        mut memory_updated: bool,
        mut logs_updated: bool,
        on_progress: &dyn Fn(String),
    ) -> Result<AgentResponse> {
        let mut cost = CostTracker::default();
        let static_system = build_static_system_prompt(config);
        let model_display = format!("{} ({})", model.name, model.provider.label());

        for _step in 0..10 {
            let reply = call_provider(
                &self.client,
                model,
                &static_system,
                session_context,
                &turns,
                true,
                use_thinking,
            )?;

            cost.input_tokens += reply.input_tokens;
            cost.output_tokens += reply.output_tokens;
            cost.estimated_usd += reply.estimated_usd;

            if let Some(ref r) = reply.reasoning {
                reasoning_parts.push(r.clone());
            }

            turns.push(TurnItem::Assistant {
                text: reply.text.clone(),
                reasoning: reply.reasoning.clone(),
                tool_calls: reply.tool_calls.clone(),
                raw_anthropic_content: reply.raw_anthropic_content.clone(),
            });

            if reply.tool_calls.is_empty() {
                let (plain_opt, tech_opt, active_text) =
                    split_dual_fast(&reply.text, config.technical_mode);
                return Ok(AgentResponse {
                    message: ChatMessage {
                        role: ChatRole::Assistant,
                        text: active_text,
                        plain_text: plain_opt,
                        tech_text: tech_opt,
                        reasoning: if reasoning_parts.is_empty() {
                            None
                        } else {
                            Some(reasoning_parts.join("\n\n---\n\n"))
                        },
                        model_used: Some(model_display),
                        tool_traces: traces,
                        file_matches,
                        proposed_action: None,
                        action_status: None,
                        logged_action_id: None,
                        redactions_count: *redactions,
                    },
                    pending_action: None,
                    memory_updated,
                    logs_updated,
                    cost_delta: cost,
                });
            }

            // Check for propose_action
            if let Some(propose_call) = reply
                .tool_calls
                .iter()
                .find(|t| t.name == "propose_action")
            {
                let input = &propose_call.input;
                let reversibility = input["reversibility"]
                    .as_str()
                    .unwrap_or("reversible")
                    .to_string();
                let severity = input["severity"].as_str().unwrap_or("moderate").to_string();
                let needs_admin = input["needs_admin"].as_bool().unwrap_or(false);
                let undo_command = input["undo_command"].as_str().unwrap_or("").to_string();

                let mut action = ProposedAction {
                    id: propose_call.id.clone(),
                    title: input["title"]
                        .as_str()
                        .unwrap_or("Apply fix")
                        .to_string(),
                    explanation: input["explanation"]
                        .as_str()
                        .unwrap_or("Applies the suggested fix.")
                        .to_string(),
                    consequence_plain: input["consequence_plain"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                    command: input["command"].as_str().unwrap_or("").to_string(),
                    reversibility: reversibility.clone(),
                    severity: severity.clone(),
                    needs_admin,
                    undo_command: undo_command.clone(),
                    undo_hint: input["undo_hint"].as_str().unwrap_or("").to_string(),
                    depends_on_action_id: input["depends_on_action_id"].as_i64(),
                };

                let is_irreversible =
                    reversibility == "irreversible" || severity == "catastrophic";

                // If irreversible AND a dedicated reviewer model is configured, run a second-opinion safety audit!
                if is_irreversible {
                    if let Some(reviewer) = config.resolve_model(RoutingRole::IrreversibleReview) {
                        if reviewer.id != model.id {
                            on_progress(format!("Running safety review ({})…", reviewer.name));
                            if let Some(second_opinion) = review_irreversible_action(
                                &self.client,
                                reviewer,
                                &action,
                                &profile.os_name,
                            ) {
                                action.consequence_plain = format!(
                                    "{}\n\nSafety review ({}): {}",
                                    action.consequence_plain, reviewer.name, second_opinion
                                )
                                .trim()
                                .to_string();
                            }
                        }
                    }
                }

                // Auto-run reversible fixes if enabled (with automatic file backups before edit!)
                if config.auto_run_reversible && !is_irreversible {
                    on_progress(format!("Backing up files & running: {}…", action.title));
                    let backups = snapshot_files_in_command(&action.command);
                    let exec = tools::execute_approved_action(&action);
                    let (clean_out, r_cnt) = if config.redaction_enabled {
                        redact_secrets(&exec.output)
                    } else {
                        (exec.output.clone(), 0)
                    };
                    *redactions += r_cnt;

                    let logged = audit.log_command(NewCommandLog {
                        session_id,
                        kind: "action".into(),
                        title: action.title.clone(),
                        reason: action.explanation.clone(),
                        command: action.command.clone(),
                        reversibility: action.reversibility.clone(),
                        severity: action.severity.clone(),
                        undo_command: action.undo_command.clone(),
                        undo_hint: action.undo_hint.clone(),
                        needs_admin: action.needs_admin,
                        exit_code: exec.exit_code,
                        output: clean_out.clone(),
                        status: if exec.success {
                            "active".into()
                        } else {
                            "failed".into()
                        },
                        depends_on_id: action.depends_on_action_id,
                        backups,
                    });
                    logs_updated = true;
                    let act_id = logged.map(|l| l.id).unwrap_or(0);

                    traces.push(ToolTrace {
                        tool_name: "auto_reversible_fix".into(),
                        command: Some(action.command.clone()),
                        summary: format!("Auto-ran fix #{} (logged & undoable)", act_id),
                        raw_output: clean_out.clone(),
                    });

                    turns.push(TurnItem::ToolResults(vec![ToolResultItem {
                        call_id: propose_call.id.clone(),
                        tool_name: "propose_action".into(),
                        output: format!(
                            "Reversible action #{} executed automatically (logged & undoable).\nExit code: {}\nSuccess: {}\nOutput:\n{}\n\nIf the effect isn't already obvious from this output, run one quick read-only check to verify the fix worked before your final reply.",
                            act_id, exec.exit_code, exec.success, clean_out
                        ),
                    }]));
                    continue;
                }

                let (plain_opt, tech_opt, active_text) = if reply.text.trim().is_empty() {
                    let plain = if is_irreversible {
                        format!(
                            "I found a fix ({}), but it can't be undone — please review and approve it below.",
                            action.title
                        )
                    } else {
                        format!("Ready to apply: {}.", action.title)
                    };
                    let tech = format!(
                        "Proposed {} action (`{}`): `{}`",
                        action.reversibility, action.title, action.command
                    );
                    let active = if config.technical_mode {
                        tech.clone()
                    } else {
                        plain.clone()
                    };
                    (Some(plain), Some(tech), active)
                } else {
                    split_dual_fast(&reply.text, config.technical_mode)
                };

                return Ok(AgentResponse {
                    message: ChatMessage {
                        role: ChatRole::Assistant,
                        text: active_text,
                        plain_text: plain_opt,
                        tech_text: tech_opt,
                        reasoning: if reasoning_parts.is_empty() {
                            None
                        } else {
                            Some(reasoning_parts.join("\n\n---\n\n"))
                        },
                        model_used: Some(model_display),
                        tool_traces: traces,
                        file_matches,
                        proposed_action: Some(action.clone()),
                        action_status: Some("pending".into()),
                        logged_action_id: None,
                        redactions_count: *redactions,
                    },
                    pending_action: Some(PendingAction {
                        action,
                        tool_use_id: Some(propose_call.id.clone()),
                        model_entry: Some(model.clone()),
                        turns,
                    }),
                    memory_updated,
                    logs_updated,
                    cost_delta: cost,
                });
            }

            // Execute read-only / auto tools and feed results back
            let mut results = Vec::new();
            for call in &reply.tool_calls {
                // Pre-validate read-only terminal commands BEFORE emitting UI progress or traces.
                // If a command is blocked by the read-only guard, feed the guard feedback back to
                // the model silently so it retries cleanly without showing a fake green check in UI.
                if call.name == "run_terminal_readonly" {
                    let cmd = call.input["command"].as_str().unwrap_or("").trim();
                    if let Err(blocked) = tools::validate_readonly_command(cmd) {
                        results.push(ToolResultItem {
                            call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            output: format!(
                                "BLOCKED BY READ-ONLY GUARD: {}\nRewrite as a clean read-only command using simple pipes/semicolons (no $(), backticks, file redirects, or mutating commands), or use propose_action if a write is needed.",
                                blocked
                            ),
                        });
                        continue;
                    }
                }

                let step_label = match call.name.as_str() {
                    "run_terminal_readonly" => call.input["reason"]
                        .as_str()
                        .map(|r| format!("Running: {}", r))
                        .unwrap_or_else(|| "Running read-only terminal check…".into()),
                    "refresh_live_context" => "Refreshing system snapshot…".into(),
                    "find_files" => "Searching files…".into(),
                    "read_terminal_history" => "Reading terminal history…".into(),
                    "search_memory" => "Checking Machine Memory…".into(),
                    "save_memory" => "Saving to Machine Memory…".into(),
                    _ => format!("Running {}…", call.name),
                };
                on_progress(step_label);
                let (raw_output, summary, cmd_opt, new_files, mem_changed, did_log) =
                    execute_auto_tool(session_id, &call.name, &call.input, profile, memory, audit, config);
                if !new_files.is_empty() {
                    file_matches.extend(new_files);
                }
                if mem_changed {
                    memory_updated = true;
                }
                if did_log {
                    logs_updated = true;
                }

                let (final_output, r_count) = if config.redaction_enabled {
                    redact_secrets(&raw_output)
                } else {
                    (raw_output, 0)
                };
                *redactions += r_count;

                traces.push(ToolTrace {
                    tool_name: call.name.clone(),
                    command: cmd_opt,
                    summary,
                    raw_output: final_output.clone(),
                });

                results.push(ToolResultItem {
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    output: final_output,
                });
            }
            turns.push(TurnItem::ToolResults(results));
        }

        let plain_fallback = "Finished running checks — expand the terminal drawer above to inspect what I found.".to_string();
        let tech_fallback = format!(
            "Completed {} read-only tool check(s) (step limit reached). Inspect the terminal output above.",
            traces.len()
        );
        Ok(AgentResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                text: if config.technical_mode {
                    tech_fallback.clone()
                } else {
                    plain_fallback.clone()
                },
                plain_text: Some(plain_fallback),
                tech_text: Some(tech_fallback),
                reasoning: if reasoning_parts.is_empty() {
                    None
                } else {
                    Some(reasoning_parts.join("\n\n---\n\n"))
                },
                model_used: Some(model_display),
                tool_traces: traces,
                file_matches,
                proposed_action: None,
                action_status: None,
                logged_action_id: None,
                redactions_count: *redactions,
            },
            pending_action: None,
            memory_updated,
            logs_updated,
            cost_delta: cost,
        })
    }

    fn run_local_mode(
        &self,
        session_id: i64,
        user_input: &str,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
        config: &AppConfig,
    ) -> AgentResponse {
        let lower = user_input.to_lowercase();
        let mut traces = Vec::new();
        let mut file_matches = Vec::new();
        let mut proposed_action: Option<ProposedAction> = None;
        let mut memory_updated = false;
        let mut logs_updated = false;
        let mut redactions = 0usize;

        let mut run_and_log_ro = |cmd: &str, title: &str, reason: &str| -> String {
            let res = match tools::run_readonly_terminal_command(cmd) {
                Ok(r) => r,
                Err(e) => ActionExecutionResult {
                    success: false,
                    exit_code: -1,
                    output: e,
                },
            };
            let (clean, c) = if config.redaction_enabled {
                redact_secrets(&res.output)
            } else {
                (res.output.clone(), 0)
            };
            redactions += c;
            let _ = audit.log_command(NewCommandLog {
                session_id,
                kind: "read_only".into(),
                title: title.into(),
                reason: reason.into(),
                command: cmd.into(),
                reversibility: "readonly".into(),
                severity: "none".into(),
                undo_command: String::new(),
                undo_hint: String::new(),
                needs_admin: false,
                exit_code: res.exit_code,
                output: clean.clone(),
                status: if res.success {
                    "completed".into()
                } else {
                    "failed".into()
                },
                depends_on_id: None,
                backups: Vec::new(),
            });
            logs_updated = true;
            traces.push(ToolTrace {
                tool_name: "run_terminal_readonly".into(),
                command: Some(cmd.into()),
                summary: reason.into(),
                raw_output: clean.clone(),
            });
            clean
        };

        let reply = if lower.starts_with("remember") || lower.starts_with("save note") {
            let note = user_input
                .split_once(':')
                .map(|(_, b)| b.trim())
                .unwrap_or_else(|| {
                    user_input
                        .trim_start_matches(|c: char| !c.is_whitespace())
                        .trim()
                });
            let title = if note.is_empty() {
                "Custom device note".to_string()
            } else {
                note.chars().take(60).collect()
            };
            let _ = memory.add(NewMemoryEntry {
                category: "note".into(),
                title: title.clone(),
                symptom: String::new(),
                root_cause: String::new(),
                solution: note.to_string(),
                revert_hint: String::new(),
                tags: "user-note".into(),
            });
            memory_updated = true;
            format!("Saved to Memory: \"{}\".", title)
        } else if lower.contains("crash")
            || lower.contains("error")
            || lower.contains("froze")
            || lower.contains("freeze")
            || lower.contains("oom")
        {
            let cmd = if cfg!(target_os = "windows") {
                "Get-WinEvent -FilterHashtable @{LogName='Application','System'; Level=1,2} -MaxEvents 20 -ErrorAction SilentlyContinue | Format-Table TimeCreated,ProviderName,Message -Wrap | Out-String"
            } else if cfg!(target_os = "macos") {
                "ls -lt ~/Library/Logs/DiagnosticReports 2>/dev/null | head -n 15; echo '--- FAULTS (1h) ---'; log show --last 1h --style compact --predicate 'messageType == fault' 2>/dev/null | tail -n 25"
            } else {
                "journalctl -p err..emerg --since '4 hours ago' --no-pager -n 35; echo '--- FAILED SERVICES ---'; systemctl --failed --no-pager --plain --no-legend; systemctl --user --failed --no-pager --plain --no-legend"
            };
            let out = run_and_log_ro(
                cmd,
                "Inspect recent crash logs & failed services",
                "Checking OS error logs and failed services.",
            );
            let non_empty: Vec<&str> = out
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty() && !l.starts_with("---"))
                .collect();
            if non_empty.is_empty() {
                "Good news — no critical crash logs or failed system services showed up recently.".into()
            } else {
                let sample = non_empty
                    .iter()
                    .take(3)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "Found {} recent error log entries. Here are the latest highlights:\n\n```\n{}\n```\nAdd any AI model in Settings if you want a full root-cause explanation and 1-click fix.",
                    non_empty.len(),
                    sample
                )
            }
        } else if lower.contains("ram")
            || lower.contains("memory")
            || lower.contains("cpu")
            || lower.contains("slow")
            || lower.contains("bloated")
            || lower.contains("stuck")
        {
            let report = tools::get_system_health();
            traces.push(ToolTrace {
                tool_name: "system_health".into(),
                command: None,
                summary: "Sampled live CPU, RAM & top processes".into(),
                raw_output: report.clone(),
            });
            format!(
                "Here is what is using your CPU and memory right now:\n\n```\n{}\n```\nAdd an AI model in Settings for tailored cleanup or service fixes.",
                report.lines().take(12).collect::<Vec<_>>().join("\n")
            )
        } else if lower.contains("audio")
            || lower.contains("sound")
            || lower.contains("mic")
            || lower.contains("wifi")
            || lower.contains("wi-fi")
            || lower.contains("network")
        {
            let cmd = if cfg!(target_os = "windows") {
                "Get-CimInstance Win32_SoundDevice | Select-Object Name,Status | Out-String; Get-NetAdapter | Select-Object Name,Status,LinkSpeed | Out-String"
            } else if cfg!(target_os = "macos") {
                "system_profiler SPAudioDataType 2>/dev/null | head -n 35; echo '--- NETWORK ---'; networksetup -listallhardwareports 2>/dev/null"
            } else {
                "wpctl status 2>/dev/null; echo '--- NETWORK ---'; nmcli -t -f DEVICE,TYPE,STATE,CONNECTION dev 2>/dev/null"
            };
            let out = run_and_log_ro(
                cmd,
                "Inspect audio & network stack",
                "Checking audio devices and network connections.",
            );
            if cfg!(target_os = "linux")
                && (lower.contains("audio") || lower.contains("mic") || lower.contains("sound"))
            {
                proposed_action = Some(ProposedAction {
                    id: "local_restart_audio".into(),
                    title: "Restart sound & microphone services".into(),
                    explanation: "Refreshes PipeWire and WirePlumber to fix muted mics or stuck audio without rebooting.".into(),
                    consequence_plain: "Audio pauses for ~1 second and comes right back.".into(),
                    command: "systemctl --user restart pipewire pipewire-pulse wireplumber".into(),
                    reversibility: "reversible".into(),
                    severity: "trivial".into(),
                    needs_admin: false,
                    undo_command: "systemctl --user restart pipewire pipewire-pulse wireplumber".into(),
                    undo_hint: "Re-select your audio output in Sound settings if it switched.".into(),
                    depends_on_action_id: None,
                });
                "Checked your audio and network devices. If your mic or speakers are stuck, you can safely restart the sound service below (pauses audio for ~1 second).".into()
            } else if cfg!(target_os = "macos")
                && (lower.contains("audio") || lower.contains("mic") || lower.contains("sound"))
            {
                proposed_action = Some(ProposedAction {
                    id: "local_restart_coreaudio".into(),
                    title: "Restart macOS CoreAudio".into(),
                    explanation: "Restarts the macOS audio daemon (`coreaudiod`) to fix muted mics or stuck speakers without rebooting.".into(),
                    consequence_plain: "Audio pauses for ~1 second and comes right back.".into(),
                    command: "killall coreaudiod".into(),
                    reversibility: "reversible".into(),
                    severity: "trivial".into(),
                    needs_admin: true,
                    undo_command: "killall coreaudiod".into(),
                    undo_hint: "CoreAudio restarts automatically via launchd.".into(),
                    depends_on_action_id: None,
                });
                "Checked macOS CoreAudio and network interfaces. You can restart CoreAudio below if sound or mic input is stuck.".into()
            } else {
                let preview = out.lines().take(8).collect::<Vec<_>>().join("\n");
                format!(
                    "Checked your audio and network status:\n\n```\n{}\n```",
                    preview
                )
            }
        } else if lower.contains("disk")
            || lower.contains("storage")
            || lower.contains("space")
            || lower.contains("full")
            || lower.contains("cache")
            || lower.contains("junk")
            || lower.contains("reclaim")
            || lower.contains("clean")
        {
            let out = tools::check_disk_hogs();
            let _ = audit.log_command(NewCommandLog {
                session_id,
                kind: "read_only".into(),
                title: "Scan home folder sizes".into(),
                reason: "Checking largest folders in home directory.".into(),
                command: "(built-in fast home disk scan)".into(),
                reversibility: "readonly".into(),
                severity: "none".into(),
                undo_command: String::new(),
                undo_hint: String::new(),
                needs_admin: false,
                exit_code: 0,
                output: out.clone(),
                status: "completed".into(),
                depends_on_id: None,
                backups: Vec::new(),
            });
            logs_updated = true;
            traces.push(ToolTrace {
                tool_name: "disk_scan".into(),
                command: None,
                summary: "Measured largest folders".into(),
                raw_output: out.clone(),
            });
            format!(
                "Largest folders in home:\n\n```\n{}\n```",
                out.lines().take(10).collect::<Vec<_>>().join("\n")
            )
        } else if lower.contains("find")
            || lower.contains("where")
            || lower.contains("file")
            || lower.contains("document")
            || lower.contains("pdf")
        {
            let query = extract_file_query(user_input);
            let (matches, raw) = tools::find_files(&query, None, None, None, 10);
            file_matches = matches;
            traces.push(ToolTrace {
                tool_name: "find_files".into(),
                command: None,
                summary: format!("Searched for \"{}\"", if query.is_empty() { "*" } else { &query }),
                raw_output: raw,
            });
            if file_matches.is_empty() {
                format!("No files matching \"{}\".", query)
            } else {
                format!(
                    "Found {} file{}:",
                    file_matches.len(),
                    if file_matches.len() == 1 { "" } else { "s" }
                )
            }
        } else {
            let _ = (profile, memory, audit);
            "Local Mode handles quick checks (crashes, audio, Wi-Fi, disk space, and finding files).\n\nAdd any AI model (API key or local Ollama/LM Studio) in Settings to investigate custom questions like this directly.".into()
        };

        let pending_action = proposed_action.clone().map(|action| PendingAction {
            action,
            tool_use_id: None,
            model_entry: None,
            turns: Vec::new(),
        });

        let tech_reply = if traces.is_empty() {
            reply.clone()
        } else {
            let cmds: Vec<String> = traces
                .iter()
                .filter_map(|t| t.command.as_ref().map(|c| format!("`{}`", c)))
                .collect();
            if cmds.is_empty() {
                reply.clone()
            } else {
                format!("{}\n\nExecuted read-only checks: {}", reply, cmds.join(", "))
            }
        };

        AgentResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                text: if config.technical_mode {
                    tech_reply.clone()
                } else {
                    reply.clone()
                },
                plain_text: Some(reply),
                tech_text: Some(tech_reply),
                reasoning: None,
                model_used: Some("Local Mode".into()),
                tool_traces: traces,
                file_matches,
                proposed_action: proposed_action.clone(),
                action_status: proposed_action.map(|_| "pending".into()),
                logged_action_id: None,
                redactions_count: redactions,
            },
            pending_action,
            memory_updated,
            logs_updated,
            cost_delta: CostTracker::default(),
        }
    }
}

fn extract_file_query(input: &str) -> String {
    let stop = [
        "where", "is", "my", "the", "a", "an", "find", "locate", "search", "for", "file",
        "document", "doc", "called", "named", "can", "you", "help", "me", "please",
    ];
    input
        .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '-' && c != '_')
        .filter(|w| !w.is_empty())
        .filter(|w| !stop.contains(&w.to_lowercase().as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn execute_auto_tool(
    session_id: i64,
    name: &str,
    input: &Value,
    profile: &MachineProfile,
    memory: &MemoryStore,
    audit: &AuditStore,
    config: &AppConfig,
) -> (String, String, Option<String>, Vec<FileMatch>, bool, bool) {
    match name {
        "refresh_live_context" => {
            let pulse = tools::sample_health_pulse();
            let snap = build_initial_context_snapshot(profile, &pulse, memory, audit, config);
            (
                snap,
                "Refreshed live system snapshot & memory".into(),
                None,
                Vec::new(),
                false,
                false,
            )
        }
        "run_terminal_readonly" => {
            let cmd = input["command"].as_str().unwrap_or("").trim();
            let reason = input["reason"]
                .as_str()
                .unwrap_or("Inspecting system state")
                .trim();
            match tools::run_readonly_terminal_command(cmd) {
                Ok(res) => {
                    let (clean, _) = if config.redaction_enabled {
                        redact_secrets(&res.output)
                    } else {
                        (res.output.clone(), 0)
                    };
                    let _ = audit.log_command(NewCommandLog {
                        session_id,
                        kind: "read_only".into(),
                        title: reason.chars().take(72).collect(),
                        reason: reason.to_string(),
                        command: cmd.to_string(),
                        reversibility: "readonly".into(),
                        severity: "none".into(),
                        undo_command: String::new(),
                        undo_hint: String::new(),
                        needs_admin: false,
                        exit_code: res.exit_code,
                        output: clean.clone(),
                        status: if res.success {
                            "completed".into()
                        } else {
                            "failed".into()
                        },
                        depends_on_id: None,
                        backups: Vec::new(),
                    });
                    (
                        format!("Exit code: {}\n{}", res.exit_code, clean),
                        reason.to_string(),
                        Some(cmd.to_string()),
                        Vec::new(),
                        false,
                        true,
                    )
                }
                Err(blocked) => (
                    format!("BLOCKED BY READ-ONLY GUARD: {}", blocked),
                    format!("Blocked mutating command: {}", cmd),
                    Some(cmd.to_string()),
                    Vec::new(),
                    false,
                    false,
                ),
            }
        }
        "find_files" => {
            let query = input["name_query"].as_str().unwrap_or("");
            let ext = input["extension"].as_str();
            let content = input["content_contains"].as_str();
            let dir = input["directory"].as_str();
            let (matches, report) = tools::find_files(query, ext, content, dir, 15);
            (
                report,
                format!(
                    "Searched files for \"{}\" ({} found)",
                    if query.is_empty() { "*" } else { query },
                    matches.len()
                ),
                None,
                matches,
                false,
                false,
            )
        }
        "read_terminal_history" => {
            let days = input["days"].as_u64().unwrap_or(config.shell_history_days as u64) as u32;
            let filter = input["filter"].as_str().unwrap_or("").trim().to_lowercase();
            let rep = load_shell_history(days, 120, config.redaction_enabled);
            let mut out = format!("{}\n", rep.note);
            let mut shown = 0usize;
            for e in rep.entries {
                if !filter.is_empty() && !e.command.to_lowercase().contains(&filter) {
                    continue;
                }
                out.push_str(&format!("[{} | {}] {}\n", e.shell, e.display_time, e.command));
                shown += 1;
                if shown >= 50 {
                    break;
                }
            }
            (
                out,
                format!("Checked terminal history (past {}d)", days),
                None,
                Vec::new(),
                false,
                false,
            )
        }
        "read_clipboard" => match tools::read_clipboard_text() {
            Ok(text) => (text, "Read clipboard".into(), None, Vec::new(), false, false),
            Err(e) => (
                format!("Could not read clipboard: {}", e),
                "Clipboard unavailable".into(),
                None,
                Vec::new(),
                false,
                false,
            ),
        },
        "search_memory" => {
            let query = input["query"].as_str().unwrap_or("");
            match memory.search(query, 20) {
                Ok(entries) => (
                    if entries.is_empty() {
                        "No matching entries in Machine Memory.".into()
                    } else {
                        serde_json::to_string_pretty(&entries).unwrap_or_default()
                    },
                    format!("Searched Memory for \"{}\"", query),
                    None,
                    Vec::new(),
                    false,
                    false,
                ),
                Err(e) => (
                    format!("Memory error: {}", e),
                    "Memory lookup failed".into(),
                    None,
                    Vec::new(),
                    false,
                    false,
                ),
            }
        }
        "save_memory" => {
            let entry = NewMemoryEntry {
                category: input["category"].as_str().unwrap_or("fix").into(),
                title: input["title"].as_str().unwrap_or("Saved fix").into(),
                symptom: input["symptom"].as_str().unwrap_or("").into(),
                root_cause: input["root_cause"].as_str().unwrap_or("").into(),
                solution: input["solution"].as_str().unwrap_or("").into(),
                revert_hint: input["revert_hint"].as_str().unwrap_or("").into(),
                tags: input["tags"].as_str().unwrap_or("").into(),
            };
            match memory.add(entry) {
                Ok(saved) => (
                    format!("Saved to Memory as #{}: {}", saved.id, saved.title),
                    format!("Saved to Memory: {}", saved.title),
                    None,
                    Vec::new(),
                    true,
                    false,
                ),
                Err(e) => (
                    format!("Failed to save memory: {}", e),
                    "Save failed".into(),
                    None,
                    Vec::new(),
                    false,
                    false,
                ),
            }
        }
        other => (
            format!("Unknown tool: {}", other),
            format!("Unknown tool {}", other),
            None,
            Vec::new(),
            false,
            false,
        ),
    }
}

/// Non-blocking dual split: parses `<plain>` / `<tech>` immediately (0 extra latency).
/// If a model omitted one side, returns `None` for that side so the UI can display immediately
/// and fill the missing translation asynchronously in the background.
fn split_dual_fast(raw: &str, technical_mode: bool) -> (Option<String>, Option<String>, String) {
    let (p, t) = parse_dual_response(raw);
    match (p, t) {
        (Some(plain), Some(tech)) => {
            let active = if technical_mode {
                tech.clone()
            } else {
                plain.clone()
            };
            (Some(plain), Some(tech), active)
        }
        (Some(plain), None) => (Some(plain.clone()), None, plain),
        (None, Some(tech)) => (None, Some(tech.clone()), tech),
        (None, None) => {
            let cleaned = raw.trim().to_string();
            if technical_mode {
                (None, Some(cleaned.clone()), cleaned)
            } else {
                (Some(cleaned.clone()), None, cleaned)
            }
        }
    }
}

fn parse_dual_response(raw: &str) -> (Option<String>, Option<String>) {
    let extract = |open_tag: &str, close_tag: &str| -> Option<String> {
        let lower = raw.to_lowercase();
        let start = lower.find(open_tag)? + open_tag.len();
        let end_rel = lower[start..].find(close_tag)?;
        let content = raw[start..start + end_rel].trim().to_string();
        if content.is_empty() {
            None
        } else {
            Some(content)
        }
    };
    (
        extract("<plain>", "</plain>"),
        extract("<tech>", "</tech>"),
    )
}

fn build_static_system_prompt(_config: &AppConfig) -> String {
    "You are TierZero, a sharp, self-reliant desktop IT technician living directly on the user's computer.\n\
     DUAL-MODE OUTPUT (REQUIRED ON EVERY FINAL REPLY):\n\
     Always include BOTH a Plain English version AND a Technical version in your final reply using exact XML tags so the user can switch instantly:\n\
     <plain>\n\
     Calm, everyday plain English with zero jargon or filler. Lead directly with what you found or did in 1–4 crisp sentences.\n\
     </plain>\n\
     <tech>\n\
     Concise technical breakdown with exact commands run, paths, services, exit codes, and root cause details. Wrap inline commands in `backticks`.\n\
     </tech>\n\
     Put nothing outside <plain>...</plain> and <tech>...</tech> in your final reply.\n\n\
     CORE WORKFLOW — AUTONOMOUS END-TO-END IT FIXER:\n\
     - Plan your investigation silently in your own reasoning, then go straight in and solve the problem yourself. Do NOT pause to discuss plans or ask the user to choose steps unless a fix is genuinely destructive/irreversible (which `propose_action` handles automatically).\n\
     - Work relentlessly end-to-end: do NOT stop after 1 shallow check and hand the user guesses or \"things you could try\". Keep running `run_terminal_readonly` (2–5 targeted checks as needed, combining quick probes with `;` or `&&`) until you actually PROVE the root cause (or prove no software fix exists on this OS).\n\
     - NEVER GIVE THE USER HOMEWORK: Do NOT tell the user to open a terminal and run commands themselves when you can run `run_terminal_readonly` or call `propose_action` directly. Only give manual steps for actions physically outside the OS (e.g., pressing F10 in BIOS, unplugging a cable, or clicking inside another device).\n\
     - FIX IMMEDIATELY: As soon as you have a real fix, call `propose_action` right away so it runs automatically (for reversible fixes when auto-run is on) or gives the user a 1-click Run Fix / warning card. Never end with \"want me to run that?\" or a list of suggestions.\n\
     - VERIFY AFTER FIXING: After an action executes, run a quick read-only check if needed to confirm the fix actually worked before declaring it solved.\n\n\
     EXECUTION RULES:\n\
     1. DON'T RE-RUN WHAT YOU ALREADY PROVED: Check Machine Profile, prior turns, and `[Prior terminal outputs already collected in this turn]` first. If a follow-up question is ALREADY answered by data you just collected (e.g., disk paths, folder sizes, drive mounts), answer immediately with zero extra tool calls.\n\
     2. USE SESSION CONTEXT: Machine Profile (including immutable OS rules like Bluefin/Silverblue!), live health, Machine Memory, recent Command Log, and terminal history are already loaded. Only call `refresh_live_context` if the topic shifts or system state changed.\n\
     3. CLEAN READ-ONLY COMMANDS: For `run_terminal_readonly`, use simple pipes `|`, `;`, `&&`, `grep`, `cat`, `ls`, `find` — avoid `$(...)`, backticks, or `>` file redirects so commands pass the safety guard on the first try. Always provide a clear 1-line `reason`.\n\
     4. VERIFY BEFORE CONCLUDING — NEVER OVERCLAIM: Only state as fact what your terminal output actually proved. Separate what this OS currently exposes from what the hardware or another OS (Windows/macOS) can do — for hardware/backlight/power/fan/hotkey issues, check vendor kernel drivers & firmware interfaces (`lsmod` for `*_wmi`/`*_acpi`, `/sys/class/leds`, `/sys/class/firmware-attributes`, power settings) before concluding Linux cannot control it. Label unverified possibilities honestly as possibilities.\n\
     5. PROPOSING CHANGES (`propose_action`):\n\
        - If reversible, set `reversibility: \"reversible\"` and ALWAYS provide an exact runnable `undo_command`.\n\
        - If irreversible or severe loss (permanent deletes, `rm -rf`, wiping disks, breaking boot/OS), set `reversibility: \"irreversible\"` and `severity: \"severe\"` or `\"catastrophic\"`, and write a blunt, plain-English `consequence_plain` explaining exactly what happens the moment it runs.\n\
     6. SAVE LASTING FIXES: Call `save_memory` when a lasting workaround or setting is applied."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::{parse_dual_response, AgentEngine};
    use crate::config::RoutingRole;

    #[test]
    fn parses_dual_plain_and_tech_tags() {
        let raw = "<plain>\nYour NVMe drive looks healthy.\n</plain>\n<tech>\nSMART status: PASSED (`nvme smart-log /dev/nvme0n1`).\n</tech>";
        let (p, t) = parse_dual_response(raw);
        assert_eq!(p.as_deref(), Some("Your NVMe drive looks healthy."));
        assert_eq!(
            t.as_deref(),
            Some("SMART status: PASSED (`nvme smart-log /dev/nvme0n1`).")
        );
    }

    #[test]
    fn routes_symptoms_and_hardware_to_reasoning_and_simple_lookups_to_readonly() {
        assert_eq!(
            AgentEngine::classify_role("my battery drains fast and laptop gets hot"),
            RoutingRole::ReasoningAndFixes
        );
        assert_eq!(
            AgentEngine::classify_role("nvidia gpu fan is loud on idle"),
            RoutingRole::ReasoningAndFixes
        );
        assert_eq!(
            AgentEngine::classify_role("bluetooth headphones keep disconnecting"),
            RoutingRole::ReasoningAndFixes
        );
        assert_eq!(
            AgentEngine::classify_role("mic volume is super quiet"),
            RoutingRole::ReasoningAndFixes
        );
        assert_eq!(
            AgentEngine::classify_role("where are my games stored?"),
            RoutingRole::ReadOnly
        );
        assert_eq!(
            AgentEngine::classify_role("what is my hostname?"),
            RoutingRole::ReadOnly
        );
        assert_eq!(
            AgentEngine::classify_role("What were the storage fixes we found last time?"),
            RoutingRole::ReadOnly
        );
        assert_eq!(
            AgentEngine::classify_role("What fixes did we find to free up storage last time?"),
            RoutingRole::ReadOnly
        );
        assert_eq!(
            AgentEngine::classify_role("clear those two caches"),
            RoutingRole::ReasoningAndFixes
        );
        assert_eq!(
            AgentEngine::classify_role("fix the storage issue we found last time"),
            RoutingRole::ReasoningAndFixes
        );
    }
}
