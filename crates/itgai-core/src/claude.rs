use crate::audit::{AuditStore, NewCommandLog};
use crate::config::{AppConfig, ModelMode};
use crate::memory::{MemoryStore, NewMemoryEntry};
use crate::profile::MachineProfile;
use crate::redact::redact_secrets;
use crate::shell_history::{load_shell_history, shell_history_prompt_context};
use crate::tools::{self, ActionExecutionResult, FileMatch, ProposedAction};
use anyhow::{anyhow, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    pub reasoning: Option<String>,
    pub model_used: Option<String>,
    pub tool_traces: Vec<ToolTrace>,
    pub file_matches: Vec<FileMatch>,
    pub proposed_action: Option<ProposedAction>,
    pub action_status: Option<String>,
    pub logged_action_id: Option<i64>,
    pub redactions_count: usize,
}

#[derive(Debug, Clone)]
pub struct PendingAction {
    pub action: ProposedAction,
    pub tool_use_id: Option<String>,
    pub model_used: String,
    pub api_messages: Vec<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct CostTracker {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub estimated_usd: f64,
}

impl CostTracker {
    pub fn record(&mut self, model: &str, usage: &Value) {
        let inp = usage["input_tokens"].as_u64().unwrap_or(0);
        let out = usage["output_tokens"].as_u64().unwrap_or(0);
        let cache_r = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
        let cache_w = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);

        self.input_tokens += inp;
        self.output_tokens += out;
        self.cache_read_tokens += cache_r;
        self.cache_write_tokens += cache_w;

        let is_haiku = model.contains("haiku");
        let (in_rate, out_rate) = if is_haiku { (1.0, 5.0) } else { (3.0, 15.0) };
        let cost = (inp as f64 * in_rate
            + cache_w as f64 * (in_rate * 1.25)
            + cache_r as f64 * (in_rate * 0.10)
            + out as f64 * out_rate)
            / 1_000_000.0;
        self.estimated_usd += cost;
    }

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

pub struct ClaudeEngine {
    client: Client,
}

impl Default for ClaudeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeEngine {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }

    pub fn select_model(&self, prompt: &str, config: &AppConfig) -> String {
        match config.model_mode {
            ModelMode::Fast => config.fast_model.clone(),
            ModelMode::Deep => config.deep_model.clone(),
            ModelMode::Auto => {
                let lower = prompt.to_lowercase();
                let simple_lookup = (lower.starts_with("where ") || lower.starts_with("find "))
                    && !lower.contains("crash")
                    && !lower.contains("error")
                    && !lower.contains("broken")
                    && !lower.contains("fix");
                if simple_lookup {
                    config.fast_model.clone()
                } else {
                    // Default to Sonnet for thorough reasoning & terminal diagnostics
                    config.deep_model.clone()
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ask(
        &self,
        session_id: i64,
        user_input: &str,
        history: &[ChatMessage],
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
    ) -> Result<AgentResponse> {
        if !config.has_api_key() {
            return Ok(self.run_local_mode(session_id, user_input, profile, memory, audit, config));
        }

        let model = self.select_model(user_input, config);
        let mut api_messages: Vec<Value> = Vec::new();
        for msg in history.iter().rev().take(8).rev() {
            let role = match msg.role {
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
            };
            if !msg.text.trim().is_empty() {
                api_messages.push(json!({
                    "role": role,
                    "content": msg.text
                }));
            }
        }

        let (clean_input, mut redactions) = if config.redaction_enabled {
            redact_secrets(user_input)
        } else {
            (user_input.to_string(), 0)
        };
        api_messages.push(json!({
            "role": "user",
            "content": clean_input
        }));

        self.run_claude_loop(
            session_id,
            &model,
            api_messages,
            config,
            profile,
            memory,
            audit,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &mut redactions,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn continue_after_action(
        &self,
        session_id: i64,
        pending: &PendingAction,
        result: &ActionExecutionResult,
        logged_action_id: i64,
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
    ) -> Result<AgentResponse> {
        let (clean_out, mut redactions) = if config.redaction_enabled {
            redact_secrets(&result.output)
        } else {
            (result.output.clone(), 0)
        };

        if !config.has_api_key() || pending.tool_use_id.is_none() {
            let status_line = if result.success {
                if pending.action.undo_command.trim().is_empty() {
                    format!(
                        "Done — **{}** finished cleanly (logged as step #{}).",
                        pending.action.title, logged_action_id
                    )
                } else {
                    format!(
                        "Done — **{}** finished cleanly (logged as step #{}). You can undo this anytime from the **Logs → Commands** tab.",
                        pending.action.title, logged_action_id
                    )
                }
            } else {
                format!(
                    "**{}** ran into an error (exit code {}, logged as step #{}). Expand the log drawer below to inspect the output.",
                    pending.action.title, result.exit_code, logged_action_id
                )
            };
            return Ok(AgentResponse {
                message: ChatMessage {
                    role: ChatRole::Assistant,
                    text: status_line,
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
                memory_updated: false,
                logs_updated: true,
                cost_delta: CostTracker::default(),
            });
        }

        let mut api_messages = pending.api_messages.clone();
        let tool_use_id = pending.tool_use_id.clone().unwrap_or_default();
        let tool_result_text = format!(
            "User approved and executed action #{}.\nExit code: {}\nSuccess: {}\nOutput:\n{}",
            logged_action_id, result.exit_code, result.success, clean_out
        );
        api_messages.push(json!({
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": tool_result_text
            }]
        }));

        self.run_claude_loop(
            session_id,
            &pending.model_used,
            api_messages,
            config,
            profile,
            memory,
            audit,
            vec![ToolTrace {
                tool_name: "approved_action".into(),
                command: Some(pending.action.command.clone()),
                summary: format!("Executed action #{}: {}", logged_action_id, pending.action.title),
                raw_output: clean_out,
            }],
            Vec::new(),
            Vec::new(),
            &mut redactions,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_claude_loop(
        &self,
        session_id: i64,
        model: &str,
        mut api_messages: Vec<Value>,
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
        audit: &AuditStore,
        mut traces: Vec<ToolTrace>,
        mut file_matches: Vec<FileMatch>,
        mut reasoning_parts: Vec<String>,
        redactions: &mut usize,
        mut memory_updated: bool,
        mut logs_updated: bool,
    ) -> Result<AgentResponse> {
        let mut cost = CostTracker::default();
        let system_blocks = build_system_blocks(profile, memory, audit, config);
        let tools_schema = build_tools_schema();
        let mut use_thinking = config.extended_thinking;

        for _step in 0..8 {
            let mut body = json!({
                "model": model,
                "max_tokens": if use_thinking { 4096 } else { 1800 },
                "system": system_blocks,
                "tools": tools_schema,
                "messages": api_messages,
            });
            if use_thinking {
                body["thinking"] = json!({
                    "type": "enabled",
                    "budget_tokens": 2048
                });
            }

            let resp = self
                .client
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", config.anthropic_api_key.trim())
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .json(&body)
                .send()?;

            let status = resp.status();
            let payload: Value = resp.json().map_err(|e| {
                anyhow!("Could not read Claude response (HTTP {}): {}", status, e)
            })?;

            // If extended thinking isn't supported for a custom model override, retry cleanly without it
            if !status.is_success() {
                let err_msg = payload["error"]["message"]
                    .as_str()
                    .unwrap_or("Unknown Anthropic API error");
                if use_thinking && err_msg.to_lowercase().contains("thinking") {
                    use_thinking = false;
                    continue;
                }
                return Err(anyhow!("Claude API error ({}): {}", status, err_msg));
            }

            if let Some(usage) = payload.get("usage") {
                cost.record(model, usage);
            }

            let content = payload["content"].as_array().cloned().unwrap_or_default();

            let mut text_parts = Vec::new();
            let mut tool_uses = Vec::new();
            for block in &content {
                match block["type"].as_str() {
                    Some("thinking") => {
                        if let Some(t) = block["thinking"].as_str() {
                            if !t.trim().is_empty() {
                                reasoning_parts.push(t.trim().to_string());
                            }
                        }
                    }
                    Some("text") => {
                        if let Some(t) = block["text"].as_str() {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("tool_use") => tool_uses.push(block.clone()),
                    _ => {}
                }
            }

            // Preserve full assistant content (including thinking signatures) per Anthropic API spec
            api_messages.push(json!({
                "role": "assistant",
                "content": content
            }));

            if tool_uses.is_empty() {
                let reasoning = if reasoning_parts.is_empty() {
                    None
                } else {
                    Some(reasoning_parts.join("\n\n---\n\n"))
                };
                return Ok(AgentResponse {
                    message: ChatMessage {
                        role: ChatRole::Assistant,
                        text: text_parts.join("\n\n"),
                        reasoning,
                        model_used: Some(model.to_string()),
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

            // Check if Claude proposed a state-changing action
            if let Some(propose_call) = tool_uses
                .iter()
                .find(|t| t["name"].as_str() == Some("propose_action"))
            {
                let input = &propose_call["input"];
                let tool_use_id = propose_call["id"].as_str().unwrap_or("act_1").to_string();
                let reversibility = input["reversibility"]
                    .as_str()
                    .unwrap_or("reversible")
                    .to_string();
                let severity = input["severity"].as_str().unwrap_or("moderate").to_string();
                let needs_admin = input["needs_admin"].as_bool().unwrap_or(false);
                let undo_command = input["undo_command"].as_str().unwrap_or("").to_string();

                let action = ProposedAction {
                    id: tool_use_id.clone(),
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

                // Auto-run ALL reversible fixes when user enabled auto_run_reversible;
                // irreversible / severe-loss commands ALWAYS pause for explicit approval!
                let is_irreversible =
                    reversibility == "irreversible" || severity == "catastrophic";
                let can_auto_run = config.auto_run_reversible && !is_irreversible;

                if can_auto_run {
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
                    });
                    logs_updated = true;
                    let act_id = logged.map(|l| l.id).unwrap_or(0);

                    traces.push(ToolTrace {
                        tool_name: "auto_reversible_fix".into(),
                        command: Some(action.command.clone()),
                        summary: format!("Auto-ran reversible fix #{} (logged & undoable)", act_id),
                        raw_output: clean_out.clone(),
                    });

                    api_messages.push(json!({
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": format!(
                                "Reversible action #{} executed automatically per user preference (logged & undoable).\nExit code: {}\nSuccess: {}\nOutput:\n{}",
                                act_id, exec.exit_code, exec.success, clean_out
                            )
                        }]
                    }));
                    continue;
                }

                let reply_text = if text_parts.is_empty() {
                    if action.reversibility == "irreversible" {
                        format!(
                            "I found a fix (**{}**), but it is **irreversible** and requires your explicit approval below.",
                            action.title
                        )
                    } else {
                        format!(
                            "I diagnosed the issue and prepared a fix: **{}**. Review the plain-English summary below if you want me to run it.",
                            action.title
                        )
                    }
                } else {
                    text_parts.join("\n\n")
                };

                let reasoning = if reasoning_parts.is_empty() {
                    None
                } else {
                    Some(reasoning_parts.join("\n\n---\n\n"))
                };

                return Ok(AgentResponse {
                    message: ChatMessage {
                        role: ChatRole::Assistant,
                        text: reply_text,
                        reasoning,
                        model_used: Some(model.to_string()),
                        tool_traces: traces,
                        file_matches,
                        proposed_action: Some(action.clone()),
                        action_status: Some("pending".into()),
                        logged_action_id: None,
                        redactions_count: *redactions,
                    },
                    pending_action: Some(PendingAction {
                        action,
                        tool_use_id: Some(tool_use_id),
                        model_used: model.to_string(),
                        api_messages,
                    }),
                    memory_updated,
                    logs_updated,
                    cost_delta: cost,
                });
            }

            // Execute all read-only / diagnostic calls automatically & log every terminal command!
            let mut tool_results_content = Vec::new();
            for call in tool_uses {
                let id = call["id"].as_str().unwrap_or_default().to_string();
                let name = call["name"].as_str().unwrap_or_default();
                let input = &call["input"];

                let (raw_output, summary, cmd_opt, new_files, mem_changed, did_log) =
                    execute_auto_tool(session_id, name, input, memory, audit, config);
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
                    tool_name: name.to_string(),
                    command: cmd_opt,
                    summary,
                    raw_output: final_output.clone(),
                });

                tool_results_content.push(json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": final_output
                }));
            }

            api_messages.push(json!({
                "role": "user",
                "content": tool_results_content
            }));
        }

        let reasoning = if reasoning_parts.is_empty() {
            None
        } else {
            Some(reasoning_parts.join("\n\n---\n\n"))
        };
        Ok(AgentResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                text: "I ran several diagnostic checks — expand the drawer below to inspect them, or tell me what you'd like to check next.".into(),
                reasoning,
                model_used: Some(model.to_string()),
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

    /// Live Local Mode (no API key required): runs real read-only terminal commands,
    /// logs every command to the Audit Log, and produces real undoable actions to test!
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
            format!(
                "Saved to your Machine Memory: \"{}\". I'll automatically check this on every future conversation.",
                title
            )
        } else if lower.contains("crash")
            || lower.contains("error")
            || lower.contains("froze")
            || lower.contains("freeze")
            || lower.contains("oom")
        {
            let cmd = if cfg!(target_os = "windows") {
                "Get-WinEvent -FilterHashtable @{LogName='Application','System'; Level=1,2} -MaxEvents 20 -ErrorAction SilentlyContinue | Format-Table TimeCreated,ProviderName,Message -Wrap | Out-String"
            } else {
                "journalctl -p err..emerg --since '4 hours ago' --no-pager -n 35; echo '--- FAILED SERVICES ---'; systemctl --failed --no-pager --plain --no-legend; systemctl --user --failed --no-pager --plain --no-legend"
            };
            let out = run_and_log_ro(
                cmd,
                "Inspect recent crash logs & failed services",
                "User asked about recent crashes or errors; checking OS error logs and failed services.",
            );
            let lines = out.lines().filter(|l| !l.trim().is_empty()).count();
            if config.technical_mode {
                format!(
                    "Ran read-only `journalctl -p err..emerg` + `systemctl --failed` ({} lines logged to Command Log). Inspect the drawer below or connect Claude in Settings for automated root-cause triage.",
                    lines
                )
            } else {
                format!(
                    "I just checked your computer's crash logs and background services from the last 4 hours (and saved the full output in your Logs tab).\n\nI found {} lines of log entries. Add your Claude API key in Settings so I can read through them, reason step-by-step, and tell you the exact cause in plain English.",
                    lines
                )
            }
        } else if lower.contains("audio")
            || lower.contains("sound")
            || lower.contains("mic")
            || lower.contains("wifi")
            || lower.contains("wi-fi")
            || lower.contains("network")
        {
            let cmd = if cfg!(target_os = "windows") {
                "Get-CimInstance Win32_SoundDevice | Select-Object Name,Status | Out-String"
            } else {
                "wpctl status 2>/dev/null; echo '--- NETWORK ---'; nmcli -t -f DEVICE,TYPE,STATE,CONNECTION dev 2>/dev/null"
            };
            let _out = run_and_log_ro(
                cmd,
                "Inspect audio & network stack",
                "User asked about audio or Wi-Fi; inspecting PipeWire/WirePlumber and NetworkManager.",
            );
            if cfg!(target_os = "linux")
                && (lower.contains("audio") || lower.contains("mic") || lower.contains("sound"))
            {
                proposed_action = Some(ProposedAction {
                    id: "local_restart_audio".into(),
                    title: "Restart sound & microphone services".into(),
                    explanation: "Refreshes your audio system (PipeWire & WirePlumber) to unstick muted mics, silent speakers, or Bluetooth audio glitches — no reboot required.".into(),
                    consequence_plain: "Audio will pause for about 1 second and then come right back. Completely safe and trivial.".into(),
                    command: "systemctl --user restart pipewire pipewire-pulse wireplumber".into(),
                    reversibility: "reversible".into(),
                    severity: "trivial".into(),
                    needs_admin: false,
                    undo_command: "systemctl --user restart pipewire pipewire-pulse wireplumber".into(),
                    undo_hint: "Re-select your audio output in GNOME Sound settings if it switched.".into(),
                    depends_on_action_id: None,
                });
            }
            "I checked your live audio devices and network connections (logged to your Command Log). Expand the drawer below for details, or add a Claude API key in Settings for deep diagnosis.".into()
        } else if lower.contains("disk")
            || lower.contains("storage")
            || lower.contains("space")
            || lower.contains("full")
        {
            let out = tools::check_disk_hogs();
            let _ = audit.log_command(NewCommandLog {
                session_id,
                kind: "read_only".into(),
                title: "Scan home folder sizes".into(),
                reason: "User asked what is using disk space.".into(),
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
            });
            logs_updated = true;
            traces.push(ToolTrace {
                tool_name: "disk_scan".into(),
                command: None,
                summary: "Measured largest folders in your home directory".into(),
                raw_output: out.clone(),
            });
            format!(
                "Here are the biggest folders taking up space right now:\n\n```\n{}\n```",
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
                summary: format!(
                    "Searched your home folder for \"{}\" ({} matches)",
                    if query.is_empty() { "recent files" } else { &query },
                    file_matches.len()
                ),
                raw_output: raw,
            });
            if file_matches.is_empty() {
                format!(
                    "I couldn't find any files matching \"{}\". Try a shorter keyword (e.g. `find pdf`).",
                    query
                )
            } else {
                format!(
                    "Found {} matching file{} — click Open Folder on any result below:",
                    file_matches.len(),
                    if file_matches.len() == 1 { "" } else { "s" }
                )
            }
        } else {
            let mem_count = memory.list(50).map(|m| m.len()).unwrap_or(0);
            let log_count = audit.list_commands(200, "").map(|c| c.len()).unwrap_or(0);
            format!(
                "I'm running in Local Mode on {} ({}).\n\n• Machine Memory: {} saved note(s)\n• Command Audit Log: {} logged command(s)\n\nPaste your Claude API key in Settings to unlock full direct terminal investigation, step-by-step reasoning, and plain-English explanations for any issue you hit!",
                profile.os_name,
                if profile.is_immutable_os { "Immutable OS aware" } else { &profile.arch },
                mem_count,
                log_count
            )
        };

        let pending_action = proposed_action.clone().map(|action| PendingAction {
            action,
            tool_use_id: None,
            model_used: "Local Mode".into(),
            api_messages: Vec::new(),
        });

        AgentResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                text: reply,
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
    memory: &MemoryStore,
    audit: &AuditStore,
    config: &AppConfig,
) -> (String, String, Option<String>, Vec<FileMatch>, bool, bool) {
    match name {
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
                    });
                    let out = format!("Exit code: {}\n{}", res.exit_code, clean);
                    (
                        out,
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
            let summary = format!(
                "Searched files for \"{}\" ({} found)",
                if query.is_empty() { "*" } else { query },
                matches.len()
            );
            (report, summary, None, matches, false, false)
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
            if shown == 0 {
                out.push_str("No matching shell history entries found.\n");
            }
            (
                out,
                format!("Checked user's terminal history (past {}d)", days),
                None,
                Vec::new(),
                false,
                false,
            )
        }
        "read_clipboard" => match tools::read_clipboard_text() {
            Ok(text) => (
                text,
                "Read clipboard text (auto-redacted)".into(),
                None,
                Vec::new(),
                false,
                false,
            ),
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
                Ok(entries) => {
                    let out = if entries.is_empty() {
                        "No matching entries in Machine Memory.".into()
                    } else {
                        serde_json::to_string_pretty(&entries).unwrap_or_default()
                    };
                    (
                        out,
                        format!("Searched Machine Memory for \"{}\"", query),
                        None,
                        Vec::new(),
                        false,
                        false,
                    )
                }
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
                    format!("Saved to Machine Memory as #{}: {}", saved.id, saved.title),
                    format!("Saved to Machine Memory: {}", saved.title),
                    None,
                    Vec::new(),
                    true,
                    false,
                ),
                Err(e) => (
                    format!("Failed to save memory: {}", e),
                    "Failed to save memory".into(),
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

fn build_system_blocks(
    profile: &MachineProfile,
    memory: &MemoryStore,
    audit: &AuditStore,
    config: &AppConfig,
) -> Value {
    let style_rule = if config.technical_mode {
        "LANGUAGE MODE: TECHNICAL MODE IS ON.\n\
         - Speak crisply like a senior systems engineer. Include exact service names, flags, file paths, and commands directly."
    } else {
        "LANGUAGE MODE: NON-TECHNICAL / PLAIN ENGLISH (DEFAULT).\n\
         - Speak like a calm, friendly IT guy talking to a non-technical person.\n\
         - Avoid terminal jargon in your main explanation unless necessary.\n\
         - Lead with what actually happened and what we should do in 1-3 simple sentences."
    };

    let static_rules = format!(
        "You are IT gAI, a sharp desktop IT technician living directly on the user's computer.\n\
         \n\
         {}\n\
         \n\
         CORE WORKFLOW (FOLLOW STRICTLY EVERY TIME):\n\
         1. CHECK CURRENT CONTEXT FIRST — ALWAYS: Before guessing anything, carefully review the Living Machine Profile (especially immutable OS rules like Bluefin/Silverblue!), Machine Memory (past workarounds/settings), Recent IT gAI Command Log (what IT gAI itself already changed!), and the user's Recent Terminal History below.\n\
         2. INVESTIGATE DIRECTLY IN THE TERMINAL (AUTO-RUN, NO APPROVAL NEEDED): You have `run_terminal_readonly` which lets you type ANY read-only terminal command directly (`journalctl`, `dmesg`, `lspci -k`, `lsusb`, `wpctl`, `nmcli`, `systemctl status`, `cat` config files, `ss`, `flatpak list`, `rpm-ostree status`, PowerShell `Get-*`, etc.) and read the real output immediately. Always supply a clear `reason` explaining why you ran the command (it is saved to the user's audit log).\n\
         3. REASON THOROUGHLY BEFORE CONCLUDING: Never jump to short-sighted conclusions. Verify hypotheses with read-only checks first.\n\
         4. PROPOSING CHANGES (`propose_action`) — CALIBRATE SEVERITY & REVERSIBILITY HONESTLY:\n\
            - If an action can be cleanly reversed (restarting a service, changing a setting, editing a config, installing/uninstalling an app), mark `reversibility: \"reversible\"` and ALWAYS provide an exact runnable `undo_command` so the user can undo any step later. Set `severity` honestly (`trivial` for routine fixes, `moderate` for config/service changes).\n\
            - If a command can cause IRREVERSIBLE loss or severe harm (e.g., permanently deleting files, wiping disks, `rm -rf`, breaking OS/boot), mark `reversibility: \"irreversible\"` and `severity: \"severe\"` or `\"catastrophic\"`, and write a crystal-clear, unvarnished plain-English `consequence_plain` explaining EXACTLY what happens the moment it runs (e.g., \"The moment this command runs, your operating system files will be wiped and the computer will immediately become unusable.\").\n\
            - If a change builds on an earlier active IT gAI step ID (from Recent IT gAI Command Log), set `depends_on_action_id`.\n\
         5. NEVER FORGET LAST NIGHT: After applying a lasting fix, setting, or device workaround, call `save_memory` with symptom, root cause, exact fix, and undo hint.",
        style_rule
    );

    let pulse = tools::sample_health_pulse();
    let mut live_context = String::new();
    live_context.push_str("## 1. LIVING MACHINE PROFILE & LIVE HEALTH\n");
    live_context.push_str(&profile.to_prompt_context());
    live_context.push_str(&format!(
        "- Live snapshot right now: CPU {:.0}% | RAM {:.1}/{:.1} GB ({:.0}%) | GPU: {} | Primary Disk: {:.1} GB free ({:.0}% used) | Recent critical errors (15m): {}\n",
        pulse.cpu_pct,
        pulse.ram_used_gb,
        pulse.ram_total_gb,
        pulse.ram_pct,
        pulse.gpu_summary,
        pulse.disk_free_gb,
        pulse.disk_used_pct,
        pulse.recent_error_count
    ));
    live_context.push_str("\n## 2. MACHINE MEMORY LEDGER (Past fixes, settings & workarounds)\n");
    live_context.push_str(&memory.to_prompt_context(25));
    live_context.push_str("\n## 3. RECENT IT gAI COMMAND & ACTION LOG (What IT gAI already did)\n");
    live_context.push_str(&audit.recent_actions_prompt_context(15));
    live_context.push_str("\n## 4. USER'S RECENT TERMINAL HISTORY (Auto-redacted)\n");
    live_context.push_str(&shell_history_prompt_context(15, config.redaction_enabled));
    if !config.team_cheat_sheet.trim().is_empty() {
        live_context.push_str("\n## 5. TEAM / PERSONAL IT CHEAT SHEET\n");
        live_context.push_str(config.team_cheat_sheet.trim());
        live_context.push('\n');
    }

    json!([
        {
            "type": "text",
            "text": static_rules,
            "cache_control": { "type": "ephemeral" }
        },
        {
            "type": "text",
            "text": live_context
        }
    ])
}

fn build_tools_schema() -> Value {
    json!([
        {
            "name": "run_terminal_readonly",
            "description": "Auto-runs ANY strictly read-only terminal command directly (Linux sh / Windows PowerShell) and returns stdout/stderr. Use this freely to inspect logs, drivers, configs, services, ports, hardware, packages, etc. Every run is logged with your `reason`. Mutating or destructive commands are automatically blocked.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Exact read-only terminal command to run" },
                    "reason": { "type": "string", "description": "Plain-English 1-line reason why you are running this check (recorded in the user's Command Log)" }
                },
                "required": ["command", "reason"]
            }
        },
        {
            "name": "find_files",
            "description": "Fast pure-Rust file and document search across the user's home directory (renders clickable Open Folder buttons for the user).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "name_query": { "type": "string", "description": "Filename substring (can be empty when filtering by extension/content)" },
                    "extension": { "type": "string", "description": "Optional extension without dot, e.g. pdf, docx" },
                    "content_contains": { "type": "string", "description": "Optional text to search inside files" },
                    "directory": { "type": "string", "description": "Optional starting folder, e.g. ~/Documents" }
                }
            }
        },
        {
            "name": "read_terminal_history",
            "description": "Reads the user's recent shell history (bash/zsh/fish on Linux, PowerShell on Windows) for the past X days (secrets redacted).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "days": { "type": "integer", "description": "Past N days to look back (default 7)" },
                    "filter": { "type": "string", "description": "Optional keyword filter" }
                }
            }
        },
        {
            "name": "read_clipboard",
            "description": "Reads the user's current clipboard text (secrets redacted) when they refer to an error they copied.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "search_memory",
            "description": "Searches the local Machine Memory ledger of past fixes, workarounds, and settings.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "save_memory",
            "description": "Saves a confirmed fix, setting, or device workaround to Machine Memory so IT gAI never forgets it.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "category": { "type": "string", "enum": ["fix", "workaround", "setting", "quirk", "note"] },
                    "title": { "type": "string" },
                    "symptom": { "type": "string" },
                    "root_cause": { "type": "string" },
                    "solution": { "type": "string" },
                    "revert_hint": { "type": "string" },
                    "tags": { "type": "string" }
                },
                "required": ["category", "title", "solution"]
            }
        },
        {
            "name": "propose_action",
            "description": "Proposes a state-changing terminal command to fix the user's issue. Always provide an exact runnable `undo_command` for reversible actions, and a stark plain-English `consequence_plain` for irreversible actions.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short human-friendly title" },
                    "explanation": { "type": "string", "description": "Plain-English explanation of what this fix does" },
                    "consequence_plain": { "type": "string", "description": "Clear plain-English description of the immediate impact when this runs (especially explicit for irreversible/catastrophic commands)" },
                    "command": { "type": "string", "description": "Exact terminal command to execute" },
                    "reversibility": { "type": "string", "enum": ["reversible", "irreversible"] },
                    "severity": { "type": "string", "enum": ["trivial", "moderate", "severe", "catastrophic"] },
                    "needs_admin": { "type": "boolean" },
                    "undo_command": { "type": "string", "description": "Exact command to cleanly undo this step (empty only if irreversible)" },
                    "undo_hint": { "type": "string", "description": "Plain-English explanation of how to undo" },
                    "depends_on_action_id": { "type": "integer", "description": "Optional ID of a prior IT gAI logged action this builds on" }
                },
                "required": ["title", "explanation", "consequence_plain", "command", "reversibility", "severity", "needs_admin"]
            },
            "cache_control": { "type": "ephemeral" }
        }
    ])
}
