use crate::config::{AppConfig, ModelMode};
use crate::memory::{MemoryStore, NewMemoryEntry};
use crate::profile::MachineProfile;
use crate::redact::redact_secrets;
use crate::tools::{
    self, ActionExecutionResult, FileMatch, ProposedAction,
};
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
    pub summary: String,
    pub raw_output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
    pub model_used: Option<String>,
    pub tool_traces: Vec<ToolTrace>,
    pub file_matches: Vec<FileMatch>,
    pub proposed_action: Option<ProposedAction>,
    pub action_status: Option<String>,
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

        // Approximate per-million rates: Haiku ($1/$5), Sonnet ($3/$15)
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
            .timeout(Duration::from_secs(75))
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
                let needs_deep = [
                    "crash", "freeze", "froze", "hang", "hung", "error", "broken", "fix",
                    "doesn't work", "not working", "failed", "driver", "audio", "mic", "wifi",
                    "wi-fi", "network", "bluetooth", "kernel", "oom", "killed", "why did",
                    "slow", "lag", "fan", "update", "permission",
                ]
                .iter()
                .any(|kw| lower.contains(kw));
                if needs_deep {
                    config.deep_model.clone()
                } else {
                    config.fast_model.clone()
                }
            }
        }
    }

    pub fn ask(
        &self,
        user_input: &str,
        history: &[ChatMessage],
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
    ) -> Result<AgentResponse> {
        if !config.has_api_key() {
            return Ok(self.run_local_mode(user_input, profile, memory, config));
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
            &model,
            api_messages,
            config,
            profile,
            memory,
            Vec::new(),
            Vec::new(),
            &mut redactions,
            false,
        )
    }

    pub fn continue_after_action(
        &self,
        pending: &PendingAction,
        result: &ActionExecutionResult,
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
    ) -> Result<AgentResponse> {
        let (clean_out, mut redactions) = if config.redaction_enabled {
            redact_secrets(&result.output)
        } else {
            (result.output.clone(), 0)
        };

        if !config.has_api_key() || pending.tool_use_id.is_none() {
            let status_line = if result.success {
                format!(
                    "Done! **{}** succeeded (exit code {}).\n\nWould you like me to save this fix to your **Machine Memory** so I remember it next time? (You can type `remember: ...` or add it in the Memory tab.)",
                    pending.action.title, result.exit_code
                )
            } else {
                format!(
                    "**{}** finished with an error (exit code {}). Check the output drawer below for details.",
                    pending.action.title, result.exit_code
                )
            };
            return Ok(AgentResponse {
                message: ChatMessage {
                    role: ChatRole::Assistant,
                    text: status_line,
                    model_used: Some("Local Mode".into()),
                    tool_traces: vec![ToolTrace {
                        tool_name: "approved_action".into(),
                        summary: format!("Ran: {}", pending.action.command),
                        raw_output: clean_out,
                    }],
                    file_matches: Vec::new(),
                    proposed_action: None,
                    action_status: None,
                    redactions_count: redactions,
                },
                pending_action: None,
                memory_updated: false,
                cost_delta: CostTracker::default(),
            });
        }

        let mut api_messages = pending.api_messages.clone();
        let tool_use_id = pending.tool_use_id.clone().unwrap_or_default();
        let tool_result_text = format!(
            "User APPROVED and executed the action.\nExit code: {}\nSuccess: {}\nOutput:\n{}",
            result.exit_code, result.success, clean_out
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
            &pending.model_used,
            api_messages,
            config,
            profile,
            memory,
            vec![ToolTrace {
                tool_name: "approved_action".into(),
                summary: format!("Executed: {}", pending.action.title),
                raw_output: clean_out,
            }],
            Vec::new(),
            &mut redactions,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_claude_loop(
        &self,
        model: &str,
        mut api_messages: Vec<Value>,
        config: &AppConfig,
        profile: &MachineProfile,
        memory: &MemoryStore,
        mut traces: Vec<ToolTrace>,
        mut file_matches: Vec<FileMatch>,
        redactions: &mut usize,
        mut memory_updated: bool,
    ) -> Result<AgentResponse> {
        let mut cost = CostTracker::default();
        let system_blocks = build_system_blocks(profile, memory, config);
        let tools_schema = build_tools_schema();

        for _step in 0..6 {
            let body = json!({
                "model": model,
                "max_tokens": 1200,
                "system": system_blocks,
                "tools": tools_schema,
                "messages": api_messages,
            });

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

            if !status.is_success() {
                let err_msg = payload["error"]["message"]
                    .as_str()
                    .unwrap_or("Unknown Anthropic API error");
                return Err(anyhow!("Claude API error ({}): {}", status, err_msg));
            }

            if let Some(usage) = payload.get("usage") {
                cost.record(model, usage);
            }

            let content = payload["content"]
                .as_array()
                .cloned()
                .unwrap_or_default();

            let mut text_parts = Vec::new();
            let mut tool_uses = Vec::new();
            for block in &content {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = block["text"].as_str() {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("tool_use") => tool_uses.push(block.clone()),
                    _ => {}
                }
            }

            api_messages.push(json!({
                "role": "assistant",
                "content": content
            }));

            if tool_uses.is_empty() {
                return Ok(AgentResponse {
                    message: ChatMessage {
                        role: ChatRole::Assistant,
                        text: text_parts.join("\n\n"),
                        model_used: Some(model.to_string()),
                        tool_traces: traces,
                        file_matches,
                        proposed_action: None,
                        action_status: None,
                        redactions_count: *redactions,
                    },
                    pending_action: None,
                    memory_updated,
                    cost_delta: cost,
                });
            }

            // Check if Claude proposed a fix that requires explicit user approval
            if let Some(propose_call) = tool_uses
                .iter()
                .find(|t| t["name"].as_str() == Some("propose_fix"))
            {
                let input = &propose_call["input"];
                let tool_use_id = propose_call["id"].as_str().unwrap_or("act_1").to_string();
                let action = ProposedAction {
                    id: tool_use_id.clone(),
                    title: input["title"]
                        .as_str()
                        .unwrap_or("Run suggested fix")
                        .to_string(),
                    explanation: input["explanation"]
                        .as_str()
                        .unwrap_or("This action will apply the recommended fix.")
                        .to_string(),
                    command: input["command"].as_str().unwrap_or("").to_string(),
                    risk_level: input["risk_level"].as_str().unwrap_or("low").to_string(),
                    needs_admin: input["needs_admin"].as_bool().unwrap_or(false),
                    undo_hint: input["undo_hint"].as_str().unwrap_or("").to_string(),
                };

                // If there were other read-only tools alongside propose_fix, run them first
                let reply_text = if text_parts.is_empty() {
                    format!(
                        "I found a fix I can run for you: **{}**. Review the card below and click **Approve & Run** if you'd like me to apply it.",
                        action.title
                    )
                } else {
                    text_parts.join("\n\n")
                };

                return Ok(AgentResponse {
                    message: ChatMessage {
                        role: ChatRole::Assistant,
                        text: reply_text,
                        model_used: Some(model.to_string()),
                        tool_traces: traces,
                        file_matches,
                        proposed_action: Some(action.clone()),
                        action_status: Some("pending".into()),
                        redactions_count: *redactions,
                    },
                    pending_action: Some(PendingAction {
                        action,
                        tool_use_id: Some(tool_use_id),
                        model_used: model.to_string(),
                        api_messages,
                    }),
                    memory_updated,
                    cost_delta: cost,
                });
            }

            // Otherwise execute all read-only tools automatically
            let mut tool_results_content = Vec::new();
            for call in tool_uses {
                let id = call["id"].as_str().unwrap_or_default().to_string();
                let name = call["name"].as_str().unwrap_or_default();
                let input = &call["input"];

                let (raw_output, summary, new_files, mem_changed) =
                    execute_readonly_tool(name, input, memory);
                if !new_files.is_empty() {
                    file_matches.extend(new_files);
                }
                if mem_changed {
                    memory_updated = true;
                }

                let (final_output, r_count) = if config.redaction_enabled {
                    redact_secrets(&raw_output)
                } else {
                    (raw_output, 0)
                };
                *redactions += r_count;

                traces.push(ToolTrace {
                    tool_name: name.to_string(),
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

        Ok(AgentResponse {
            message: ChatMessage {
                role: ChatRole::Assistant,
                text: "I ran several checks — expand the diagnostics drawer below to inspect the full output, or ask a follow-up question.".into(),
                model_used: Some(model.to_string()),
                tool_traces: traces,
                file_matches,
                proposed_action: None,
                action_status: None,
                redactions_count: *redactions,
            },
            pending_action: None,
            memory_updated,
            cost_delta: cost,
        })
    }

    /// Real, live local diagnostics mode when no Anthropic API key is configured yet.
    fn run_local_mode(
        &self,
        user_input: &str,
        profile: &MachineProfile,
        memory: &MemoryStore,
        config: &AppConfig,
    ) -> AgentResponse {
        let lower = user_input.to_lowercase();
        let mut traces = Vec::new();
        let mut file_matches = Vec::new();
        let mut proposed_action: Option<ProposedAction> = None;
        let mut memory_updated = false;
        let mut redactions = 0usize;

        let scrub = |s: String, r: &mut usize| -> String {
            if config.redaction_enabled {
                let (clean, c) = redact_secrets(&s);
                *r += c;
                clean
            } else {
                s
            }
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
                "Saved to your **Machine Memory**: *\"{}\"*\n\nI'll keep this in mind automatically on future chats (and synced it to `memory.md`).",
                title
            )
        } else if lower.contains("crash")
            || lower.contains("error")
            || lower.contains("froze")
            || lower.contains("freeze")
            || lower.contains("oom")
        {
            let raw = scrub(tools::get_recent_crashes(4), &mut redactions);
            let has_oom = !raw.contains("OOM Kills & Segfaults ---\nNone detected");
            let has_dumps = !raw.contains("App Coredumps ---\nNone recorded");
            let has_failed = !raw.contains("No failed system or user services");
            traces.push(ToolTrace {
                tool_name: "get_recent_crashes".into(),
                summary: "Checked system error logs, OOM kills, coredumps & failed services (last 4h)".into(),
                raw_output: raw.clone(),
            });

            let mut msg = String::from("I just scanned your live crash logs and system services (last 4 hours):\n\n");
            if has_oom {
                msg.push_str("• **Memory/Crash kill detected** — an app was killed or segfaulted recently.\n");
            } else {
                msg.push_str("• **No OOM kills or segfaults** in the last 4 hours.\n");
            }
            if has_dumps {
                msg.push_str("• **Recent app coredumps found** — expand the logs drawer below to see which app crashed.\n");
            } else {
                msg.push_str("• **No app coredumps** recorded.\n");
            }
            if has_failed {
                msg.push_str("• **One or more background services are in a failed state** (listed in the logs below).\n");
            } else {
                msg.push_str("• **All system & user services are running cleanly.**\n");
            }
            msg.push_str("\n_Add your Claude API key in **Settings** so I can read these raw logs and give you root-cause diagnosis & tailored Bluefin fixes._");
            msg
        } else if lower.contains("slow")
            || lower.contains("ram")
            || lower.contains("cpu")
            || lower.contains("memory")
            || lower.contains("fan")
            || lower.contains("lag")
        {
            let raw = scrub(tools::get_system_health(), &mut redactions);
            traces.push(ToolTrace {
                tool_name: "get_system_health".into(),
                summary: "Inspected live CPU, RAM, swap, and top running processes".into(),
                raw_output: raw.clone(),
            });
            let summary_lines: Vec<&str> = raw.lines().take(12).collect();
            format!(
                "Here is your live performance snapshot on **{}**:\n\n```\n{}\n```\n\nExpand **Diagnostics** below for the complete CPU/RAM breakdown. Add a Claude API key in **Settings** for AI-guided troubleshooting.",
                profile.os_name,
                summary_lines.join("\n")
            )
        } else if lower.contains("disk")
            || lower.contains("storage")
            || lower.contains("space")
            || lower.contains("clean")
            || lower.contains("full")
        {
            let raw = scrub(tools::check_disk_hogs(), &mut redactions);
            traces.push(ToolTrace {
                tool_name: "check_disk_hogs".into(),
                summary: "Scanned largest folders & caches in your home directory".into(),
                raw_output: raw.clone(),
            });
            if cfg!(target_os = "linux") {
                proposed_action = Some(ProposedAction {
                    id: "local_clean_trash".into(),
                    title: "Check Trash & Flatpak unused runtimes".into(),
                    explanation: "Safely checks how much space your Trash and unused Flatpak runtimes are taking (read-only preview before deleting anything).".into(),
                    command: "du -sh ~/.local/share/Trash 2>/dev/null; flatpak uninstall --unused --assumeno 2>/dev/null || true".into(),
                    risk_level: "low".into(),
                    needs_admin: false,
                    undo_hint: "Read-only check — makes no changes.".into(),
                });
            }
            format!(
                "Here are the biggest space hogs in your home folder right now:\n\n```\n{}\n```\n\nI also prepared a safe 1-click check below so you can try out the **Approval Card** workflow.",
                raw.lines().take(10).collect::<Vec<_>>().join("\n")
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
                summary: format!(
                    "Searched your home folder for \"{}\" ({} matches)",
                    if query.is_empty() { "recent files" } else { &query },
                    file_matches.len()
                ),
                raw_output: scrub(raw, &mut redactions),
            });
            if file_matches.is_empty() {
                format!(
                    "I didn't find any files matching **\"{}\"** in your home folder. Try a shorter keyword (e.g. `find invoice` or `find pdf`).",
                    query
                )
            } else {
                format!(
                    "Found **{}** matching file{} — click **Open Folder** on any result below to jump straight to it:",
                    file_matches.len(),
                    if file_matches.len() == 1 { "" } else { "s" }
                )
            }
        } else if lower.contains("audio")
            || lower.contains("sound")
            || lower.contains("mic")
            || lower.contains("wifi")
            || lower.contains("wi-fi")
            || lower.contains("network")
            || lower.contains("internet")
        {
            let raw = scrub(tools::check_network_and_audio(), &mut redactions);
            traces.push(ToolTrace {
                tool_name: "check_network_and_audio".into(),
                summary: "Checked network interfaces, DNS, internet reachability & audio devices".into(),
                raw_output: raw.clone(),
            });
            if cfg!(target_os = "linux") && (lower.contains("audio") || lower.contains("mic") || lower.contains("sound")) {
                proposed_action = Some(ProposedAction {
                    id: "local_restart_audio".into(),
                    title: "Restart PipeWire & WirePlumber audio".into(),
                    explanation: "Cleanly restarts your user audio services — fixes stuck mics, silent speakers, and Bluetooth audio hiccups on Bluefin/Linux without rebooting.".into(),
                    command: "systemctl --user restart pipewire pipewire-pulse wireplumber".into(),
                    risk_level: "low".into(),
                    needs_admin: false,
                    undo_hint: "Re-select your preferred output device in GNOME Sound settings if needed.".into(),
                });
            }
            let online = raw.contains("Online (1.1.1.1 reachable)");
            let dns_ok = raw.contains("DNS OK");
            format!(
                "Live **Network & Audio** check complete:\n\n• **Internet:** {}\n• **DNS:** {}\n• **Audio stack:** {}\n\nExpand **Diagnostics** below to inspect your exact interfaces and PipeWire sinks/sources.",
                if online { "Connected" } else { "Check needed" },
                if dns_ok { "Working" } else { "Check needed" },
                profile.audio_stack
            )
        } else {
            let pulse = tools::sample_health_pulse();
            let mem_count = memory.list(50).map(|m| m.len()).unwrap_or(0);
            format!(
                "Hey! I'm running in **Local Mode** (no Claude API key needed yet).\n\n• **Machine:** {} ({})\n• **Live status:** {} (CPU {:.0}%, RAM {:.1}/{:.1} GB)\n• **Machine Memory:** {} saved item{}\n\nTry clicking one of the quick buttons like **What crashed?**, **Why is it slow?**, **Disk hogs**, **Audio & Wi-Fi**, or ask **`find <filename>`** or **`remember: <note>`**.\n\nWhenever you're ready for full AI diagnosis & multi-step fixes, paste your Anthropic API key in **Settings**.",
                profile.os_name,
                if profile.is_immutable_os { "Immutable OS aware" } else { &profile.arch },
                pulse.summary,
                pulse.cpu_pct,
                pulse.ram_used_gb,
                pulse.ram_total_gb,
                mem_count,
                if mem_count == 1 { "" } else { "s" }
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
                model_used: Some("Local Mode".into()),
                tool_traces: traces,
                file_matches,
                proposed_action: proposed_action.clone(),
                action_status: proposed_action.map(|_| "pending".into()),
                redactions_count: redactions,
            },
            pending_action,
            memory_updated,
            cost_delta: CostTracker::default(),
        }
    }
}

fn extract_file_query(input: &str) -> String {
    let stop = [
        "where", "is", "my", "the", "a", "an", "find", "locate", "search", "for", "file",
        "document", "doc", "called", "named", "can", "you", "help", "me", "please",
    ];
    let words: Vec<&str> = input
        .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '-' && c != '_')
        .filter(|w| !w.is_empty())
        .filter(|w| !stop.contains(&w.to_lowercase().as_str()))
        .collect();
    words.join(" ")
}

fn execute_readonly_tool(
    name: &str,
    input: &Value,
    memory: &MemoryStore,
) -> (String, String, Vec<FileMatch>, bool) {
    match name {
        "get_system_health" => (
            tools::get_system_health(),
            "Checked live CPU, RAM, top processes & disks".into(),
            Vec::new(),
            false,
        ),
        "get_recent_crashes" => {
            let hours = input["hours"].as_u64().unwrap_or(4) as u32;
            (
                tools::get_recent_crashes(hours),
                format!("Scanned crash logs & failed services (last {}h)", hours),
                Vec::new(),
                false,
            )
        }
        "find_files" => {
            let query = input["name_query"].as_str().unwrap_or("");
            let ext = input["extension"].as_str();
            let content = input["content_contains"].as_str();
            let dir = input["directory"].as_str();
            let (matches, report) = tools::find_files(query, ext, content, dir, 15);
            let summary = format!(
                "Searched files matching \"{}\" ({} found)",
                if query.is_empty() { "*" } else { query },
                matches.len()
            );
            (report, summary, matches, false)
        }
        "check_disk_hogs" => (
            tools::check_disk_hogs(),
            "Measured largest folders in home directory".into(),
            Vec::new(),
            false,
        ),
        "check_network_and_audio" => (
            tools::check_network_and_audio(),
            "Checked network interfaces, DNS & audio stack".into(),
            Vec::new(),
            false,
        ),
        "read_clipboard" => match tools::read_clipboard_text() {
            Ok(text) => (text, "Read clipboard text (secrets redacted)".into(), Vec::new(), false),
            Err(e) => (
                format!("Could not read clipboard: {}", e),
                "Clipboard unavailable".into(),
                Vec::new(),
                false,
            ),
        },
        "search_memory" => {
            let query = input["query"].as_str().unwrap_or("");
            match memory.search(query, 15) {
                Ok(entries) => {
                    let out = if entries.is_empty() {
                        "No matching entries in Machine Memory.".into()
                    } else {
                        serde_json::to_string_pretty(&entries).unwrap_or_default()
                    };
                    (
                        out,
                        format!("Searched Machine Memory for \"{}\"", query),
                        Vec::new(),
                        false,
                    )
                }
                Err(e) => (format!("Memory error: {}", e), "Memory lookup failed".into(), Vec::new(), false),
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
                    Vec::new(),
                    true,
                ),
                Err(e) => (
                    format!("Failed to save memory: {}", e),
                    "Failed to save memory".into(),
                    Vec::new(),
                    false,
                ),
            }
        }
        other => (
            format!("Unknown tool: {}", other),
            format!("Unknown tool {}", other),
            Vec::new(),
            false,
        ),
    }
}

fn build_system_blocks(
    profile: &MachineProfile,
    memory: &MemoryStore,
    config: &AppConfig,
) -> Value {
    let mut dynamic_context = String::new();
    dynamic_context.push_str("## LIVING MACHINE PROFILE (Auto-discovered)\n");
    dynamic_context.push_str(&profile.to_prompt_context());
    dynamic_context.push_str("\n## MACHINE MEMORY LEDGER (Past fixes, settings & workarounds — NEVER forget these)\n");
    dynamic_context.push_str(&memory.to_prompt_context(25));
    if !config.team_cheat_sheet.trim().is_empty() {
        dynamic_context.push_str("\n## TEAM / PERSONAL IT CHEAT SHEET\n");
        dynamic_context.push_str(config.team_cheat_sheet.trim());
        dynamic_context.push('\n');
    }

    json!([
        {
            "type": "text",
            "text": "You are IT gAI, a calm, friendly, sharp desktop IT technician living directly on the user's computer.\n\
                     Communication rules:\n\
                     - The user may be non-technical. Lead with a clear, plain-English 1-3 sentence explanation upfront before details.\n\
                     - Never ask the user to paste specs, `uname -a`, or screenshots if you can inspect the machine yourself using your read-only tools.\n\
                     - Always check the Living Machine Profile first (especially immutable OS rules like Bluefin/Silverblue: NEVER suggest `dnf install` or modifying `/usr`).\n\
                     - Always check Machine Memory to see if a similar issue or workaround was already set up earlier.\n\
                     - Run read-only diagnostic tools proactively to find real root causes.\n\
                     - For ANY state-changing action (killing a process, restarting a service, clearing caches, changing settings), NEVER just tell the user to open a terminal if a clean command exists — call `propose_fix` so IT gAI renders a 1-click Approval Card with plain-English explanation and undo hint.\n\
                     - After a fix succeeds or a lasting device workaround/setting is applied, call `save_memory` so you remember it next time!"
        },
        {
            "type": "text",
            "text": dynamic_context,
            "cache_control": { "type": "ephemeral" }
        }
    ])
}

fn build_tools_schema() -> Value {
    json!([
        {
            "name": "get_system_health",
            "description": "Read-only. Returns live CPU usage, RAM/swap usage, uptime, top CPU & RAM processes, and disk free space.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_recent_crashes",
            "description": "Read-only. Inspects recent OS error logs, OOM kills, segfaults, app coredumps, and failed services.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "hours": { "type": "integer", "description": "Lookback window in hours (default 4, max 72)" }
                }
            }
        },
        {
            "name": "find_files",
            "description": "Read-only. Fast file and document search across the user's home directory by filename, extension, or text inside files.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "name_query": { "type": "string", "description": "Substring of filename (can be empty if searching by extension or content)" },
                    "extension": { "type": "string", "description": "Optional file extension without dot, e.g. pdf, docx, md" },
                    "content_contains": { "type": "string", "description": "Optional text to search inside text files" },
                    "directory": { "type": "string", "description": "Optional starting folder, e.g. ~/Documents or ~/Downloads" }
                }
            }
        },
        {
            "name": "check_disk_hogs",
            "description": "Read-only. Measures the largest directories and caches in the user's home folder.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "check_network_and_audio",
            "description": "Read-only. Inspects network interfaces, Wi-Fi/NetworkManager, internet reachability, DNS, Tailscale/VPN, and PipeWire/PulseAudio devices.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "read_clipboard",
            "description": "Read-only. Reads the user's current clipboard text (auto-redacted) when they refer to an error they copied.",
            "input_schema": { "type": "object", "properties": {} }
        },
        {
            "name": "search_memory",
            "description": "Read-only. Searches the local Machine Memory ledger of past fixes, settings, and workarounds.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keyword to search in memory (empty returns recent entries)" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "save_memory",
            "description": "Saves a confirmed fix, device quirk, or configuration change to the local Machine Memory ledger so IT gAI remembers it in future sessions.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "category": { "type": "string", "enum": ["fix", "workaround", "setting", "quirk", "note"] },
                    "title": { "type": "string", "description": "Short plain-English title" },
                    "symptom": { "type": "string" },
                    "root_cause": { "type": "string" },
                    "solution": { "type": "string", "description": "Exact fix or setting applied" },
                    "revert_hint": { "type": "string", "description": "How to undo or revert this change" },
                    "tags": { "type": "string", "description": "Comma-separated tags" }
                },
                "required": ["category", "title", "solution"]
            }
        },
        {
            "name": "propose_fix",
            "description": "Proposes a state-changing command for explicit user approval. Does NOT run automatically; shows the user an Approval Card with Approve & Run / Cancel buttons.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short human-friendly title of the fix" },
                    "explanation": { "type": "string", "description": "1-2 plain-English sentences explaining what this will do and why it is safe" },
                    "command": { "type": "string", "description": "Exact shell command to execute if approved" },
                    "risk_level": { "type": "string", "enum": ["low", "medium", "high"] },
                    "needs_admin": { "type": "boolean", "description": "True only if admin/root elevation is required" },
                    "undo_hint": { "type": "string", "description": "How to revert if needed" }
                },
                "required": ["title", "explanation", "command", "risk_level", "needs_admin"]
            },
            "cache_control": { "type": "ephemeral" }
        }
    ])
}
