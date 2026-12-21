use crate::config::{ModelEntry, ProviderKind};
use crate::local_models::resolve_local_v1_url;
use crate::memory::NewMemoryEntry;
use crate::tools::ProposedAction;
use anyhow::{anyhow, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TurnItem {
    UserText(String),
    Assistant {
        text: String,
        reasoning: Option<String>,
        tool_calls: Vec<ProviderToolCall>,
        /// Preserves Anthropic native content blocks (including thinking signatures)
        raw_anthropic_content: Option<Vec<Value>>,
    },
    ToolResults(Vec<ToolResultItem>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResultItem {
    pub call_id: String,
    pub tool_name: String,
    pub output: String,
}

#[derive(Debug, Clone)]
pub struct ProviderReply {
    pub text: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ProviderToolCall>,
    pub raw_anthropic_content: Option<Vec<Value>>,
    pub estimated_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingLevel {
    /// Disable hidden reasoning tokens for fast Read-Only lookups & Memory summaries
    Off,
    /// Balanced reasoning budget for diagnosing & fixing issues
    Balanced,
}

impl ThinkingLevel {
    fn from_bool(enabled: bool) -> Self {
        if enabled {
            Self::Balanced
        } else {
            Self::Off
        }
    }
}

/// Centralized wire-format translator so every provider honors the exact same ThinkingLevel policy.
/// Returns `true` if a provider-specific thinking parameter was attached to `body`.
fn apply_thinking_to_body(
    provider: ProviderKind,
    model_name: &str,
    level: ThinkingLevel,
    body: &mut Value,
) -> bool {
    match provider {
        ProviderKind::Anthropic => match level {
            ThinkingLevel::Balanced => {
                body["thinking"] = json!({ "type": "enabled", "budget_tokens": 2048 });
                true
            }
            ThinkingLevel::Off => false,
        },
        ProviderKind::Gemini => {
            let budget = match level {
                ThinkingLevel::Balanced => 2048,
                ThinkingLevel::Off => 0,
            };
            body["generationConfig"]["thinkingConfig"] = json!({ "thinkingBudget": budget });
            true
        }
        ProviderKind::OpenRouter => {
            body["reasoning"] = match level {
                ThinkingLevel::Balanced => json!({ "effort": "medium" }),
                ThinkingLevel::Off => json!({ "enabled": false }),
            };
            true
        }
        ProviderKind::OpenAi => {
            let lower = model_name.trim().to_lowercase();
            let supports_effort = lower.starts_with("o1")
                || lower.starts_with("o3")
                || lower.starts_with("o4")
                || lower.starts_with("gpt-5");
            if supports_effort {
                body["reasoning_effort"] = json!(match level {
                    ThinkingLevel::Balanced => "medium",
                    ThinkingLevel::Off => "low",
                });
                true
            } else {
                false
            }
        }
        ProviderKind::LocalOpenAi => match level {
            ThinkingLevel::Off => {
                body["think"] = json!(false);
                true
            }
            ThinkingLevel::Balanced => false,
        },
    }
}

fn is_thinking_param_error(status: u16, err_msg: &str) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let lower = err_msg.to_lowercase();
    lower.contains("think")
        || lower.contains("reason")
        || lower.contains("effort")
        || lower.contains("budget")
        || lower.contains("unsupported")
        || lower.contains("unknown field")
        || lower.contains("invalid")
}

pub fn call_provider(
    client: &Client,
    model: &ModelEntry,
    static_system: &str,
    live_context: &str,
    turns: &[TurnItem],
    tools_enabled: bool,
    extended_thinking: bool,
) -> Result<ProviderReply> {
    let thinking = ThinkingLevel::from_bool(extended_thinking);
    match model.provider {
        ProviderKind::Anthropic => call_anthropic(
            client,
            model,
            static_system,
            live_context,
            turns,
            tools_enabled,
            thinking,
        ),
        ProviderKind::Gemini => call_gemini(
            client,
            model,
            static_system,
            live_context,
            turns,
            tools_enabled,
            thinking,
        ),
        ProviderKind::OpenAi | ProviderKind::OpenRouter | ProviderKind::LocalOpenAi => {
            call_openai_compat(
                client,
                model,
                static_system,
                live_context,
                turns,
                tools_enabled,
                thinking,
            )
        }
    }
}

fn call_anthropic(
    client: &Client,
    model: &ModelEntry,
    static_system: &str,
    live_context: &str,
    turns: &[TurnItem],
    tools_enabled: bool,
    thinking: ThinkingLevel,
) -> Result<ProviderReply> {
    let mut messages = Vec::new();
    for t in turns {
        match t {
            TurnItem::UserText(s) => {
                messages.push(json!({ "role": "user", "content": s }));
            }
            TurnItem::Assistant {
                text,
                tool_calls,
                raw_anthropic_content,
                ..
            } => {
                if let Some(raw) = raw_anthropic_content {
                    messages.push(json!({ "role": "assistant", "content": raw }));
                } else {
                    let mut blocks = Vec::new();
                    if !text.trim().is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                    for tc in tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": tc.input
                        }));
                    }
                    messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
            TurnItem::ToolResults(results) => {
                let blocks: Vec<Value> = results
                    .iter()
                    .map(|r| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": r.call_id,
                            "content": r.output
                        })
                    })
                    .collect();
                messages.push(json!({ "role": "user", "content": blocks }));
            }
        }
    }

    let system_blocks = json!([
        {
            "type": "text",
            "text": static_system,
            "cache_control": { "type": "ephemeral" }
        },
        {
            "type": "text",
            "text": live_context
        }
    ]);

    let mut send_thinking = true;
    for attempt in 0..2 {
        let mut body = json!({
            "model": model.model_name.trim(),
            "max_tokens": if send_thinking && thinking == ThinkingLevel::Balanced { 4096 } else { 1800 },
            "system": system_blocks,
            "messages": messages,
        });
        if tools_enabled {
            body["tools"] = anthropic_tools_schema();
        }
        let attached_thinking = send_thinking
            && apply_thinking_to_body(
                ProviderKind::Anthropic,
                &model.model_name,
                thinking,
                &mut body,
            );

        let resp = client
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", model.api_key.trim())
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(&body)
            .send()?;

        let status = resp.status();
        let payload: Value = resp
            .json()
            .map_err(|e| anyhow!("Claude response error (HTTP {}): {}", status, e))?;

        if !status.is_success() {
            let err_msg = payload["error"]["message"]
                .as_str()
                .unwrap_or("Anthropic API error");
            if attempt == 0
                && attached_thinking
                && is_thinking_param_error(status.as_u16(), err_msg)
            {
                send_thinking = false;
                continue;
            }
            return Err(anyhow!("Claude ({}): {}", status, err_msg));
        }

        let content = payload["content"].as_array().cloned().unwrap_or_default();
        let mut text_parts = Vec::new();
        let mut thinking_parts = Vec::new();
        let mut tool_calls = Vec::new();

        for block in &content {
            match block["type"].as_str() {
                Some("thinking") => {
                    if let Some(t) = block["thinking"].as_str() {
                        if !t.trim().is_empty() {
                            thinking_parts.push(t.trim().to_string());
                        }
                    }
                }
                Some("text") => {
                    if let Some(t) = block["text"].as_str() {
                        text_parts.push(t.to_string());
                    }
                }
                Some("tool_use") => {
                    tool_calls.push(ProviderToolCall {
                        id: block["id"].as_str().unwrap_or("call_1").to_string(),
                        name: block["name"].as_str().unwrap_or_default().to_string(),
                        input: block["input"].clone(),
                    });
                }
                _ => {}
            }
        }

        let inp = payload["usage"]["input_tokens"].as_u64().unwrap_or(0);
        let out = payload["usage"]["output_tokens"].as_u64().unwrap_or(0);
        let cache_r = payload["usage"]["cache_read_input_tokens"]
            .as_u64()
            .unwrap_or(0);
        let is_haiku = model.model_name.contains("haiku");
        let (in_rate, out_rate) = if is_haiku { (1.0, 5.0) } else { (3.0, 15.0) };
        let cost = (inp as f64 * in_rate
            + cache_r as f64 * (in_rate * 0.1)
            + out as f64 * out_rate)
            / 1_000_000.0;

        return Ok(ProviderReply {
            text: text_parts.join("\n\n"),
            reasoning: if thinking_parts.is_empty() {
                None
            } else {
                Some(thinking_parts.join("\n\n"))
            },
            tool_calls,
            raw_anthropic_content: Some(content),
            estimated_usd: cost,
            input_tokens: inp,
            output_tokens: out,
        });
    }

    Err(anyhow!("Claude request failed"))
}

fn call_gemini(
    client: &Client,
    model: &ModelEntry,
    static_system: &str,
    live_context: &str,
    turns: &[TurnItem],
    tools_enabled: bool,
    thinking: ThinkingLevel,
) -> Result<ProviderReply> {
    let mut contents = Vec::new();
    for t in turns {
        match t {
            TurnItem::UserText(s) => {
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": s }]
                }));
            }
            TurnItem::Assistant {
                text, tool_calls, ..
            } => {
                let mut parts = Vec::new();
                if !text.trim().is_empty() {
                    parts.push(json!({ "text": text }));
                }
                for tc in tool_calls {
                    parts.push(json!({
                        "functionCall": {
                            "name": tc.name,
                            "args": tc.input
                        }
                    }));
                }
                if !parts.is_empty() {
                    contents.push(json!({
                        "role": "model",
                        "parts": parts
                    }));
                }
            }
            TurnItem::ToolResults(results) => {
                let parts: Vec<Value> = results
                    .iter()
                    .map(|r| {
                        json!({
                            "functionResponse": {
                                "name": r.tool_name,
                                "response": { "result": r.output }
                            }
                        })
                    })
                    .collect();
                contents.push(json!({
                    "role": "user",
                    "parts": parts
                }));
            }
        }
    }

    let full_system = format!("{}\n\n{}", static_system, live_context);
    let model_id = model.model_name.trim().trim_start_matches("models/");
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
        model_id
    );

    let mut send_thinking = true;
    for attempt in 0..2 {
        let mut body = json!({
            "systemInstruction": {
                "parts": [{ "text": full_system }]
            },
            "contents": contents,
            "generationConfig": {
                "maxOutputTokens": if thinking == ThinkingLevel::Balanced { 4096 } else { 2048 }
            }
        });
        if tools_enabled {
            body["tools"] = json!([{
                "functionDeclarations": gemini_tools_schema()
            }]);
        }
        let attached_thinking = send_thinking
            && apply_thinking_to_body(
                ProviderKind::Gemini,
                &model.model_name,
                thinking,
                &mut body,
            );

        let resp = client
            .post(&url)
            .header("x-goog-api-key", model.api_key.trim())
            .header("content-type", "application/json")
            .json(&body)
            .send()?;

        let status = resp.status();
        let payload: Value = resp
            .json()
            .map_err(|e| anyhow!("Gemini response error (HTTP {}): {}", status, e))?;

        if !status.is_success() {
            let err_msg = payload["error"]["message"]
                .as_str()
                .unwrap_or("Gemini API error");
            if attempt == 0
                && attached_thinking
                && is_thinking_param_error(status.as_u16(), err_msg)
            {
                send_thinking = false;
                continue;
            }
            return Err(anyhow!("Gemini ({}): {}", status, err_msg));
        }

        let parts = payload["candidates"][0]["content"]["parts"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        let mut text_parts = Vec::new();
        let mut thinking_parts = Vec::new();
        let mut tool_calls = Vec::new();

        for (idx, p) in parts.iter().enumerate() {
            if p["thought"].as_bool() == Some(true) {
                if let Some(t) = p["text"].as_str() {
                    if !t.trim().is_empty() {
                        thinking_parts.push(t.trim().to_string());
                    }
                }
            } else if let Some(t) = p["text"].as_str() {
                if !t.trim().is_empty() {
                    text_parts.push(t.to_string());
                }
            } else if let Some(fc) = p.get("functionCall") {
                let name = fc["name"].as_str().unwrap_or_default().to_string();
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(ProviderToolCall {
                    id: format!("gem_call_{}", idx),
                    name,
                    input: args,
                });
            }
        }

        let inp = payload["usageMetadata"]["promptTokenCount"]
            .as_u64()
            .unwrap_or(0);
        let out = payload["usageMetadata"]["candidatesTokenCount"]
            .as_u64()
            .unwrap_or(0);

        return Ok(ProviderReply {
            text: text_parts.join("\n\n"),
            reasoning: if thinking_parts.is_empty() {
                None
            } else {
                Some(thinking_parts.join("\n\n"))
            },
            tool_calls,
            raw_anthropic_content: None,
            estimated_usd: 0.0, // Free tier / varies
            input_tokens: inp,
            output_tokens: out,
        });
    }

    Err(anyhow!("Gemini request failed"))
}

fn call_openai_compat(
    client: &Client,
    model: &ModelEntry,
    static_system: &str,
    live_context: &str,
    turns: &[TurnItem],
    tools_enabled: bool,
    thinking: ThinkingLevel,
) -> Result<ProviderReply> {
    let base_url = match model.provider {
        ProviderKind::OpenAi => "https://api.openai.com/v1".to_string(),
        ProviderKind::OpenRouter => "https://openrouter.ai/api/v1".to_string(),
        ProviderKind::LocalOpenAi => resolve_local_v1_url(&model.base_url),
        _ => "https://api.openai.com/v1".to_string(),
    };
    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));

    let mut messages = vec![json!({
        "role": "system",
        "content": format!("{}\n\n{}", static_system, live_context)
    })];

    for t in turns {
        match t {
            TurnItem::UserText(s) => {
                messages.push(json!({ "role": "user", "content": s }));
            }
            TurnItem::Assistant {
                text, tool_calls, ..
            } => {
                if tool_calls.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": text }));
                } else {
                    let tcs: Vec<Value> = tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": serde_json::to_string(&tc.input).unwrap_or_else(|_| "{}".into())
                                }
                            })
                        })
                        .collect();
                    messages.push(json!({
                        "role": "assistant",
                        "content": if text.is_empty() { Value::Null } else { json!(text) },
                        "tool_calls": tcs
                    }));
                }
            }
            TurnItem::ToolResults(results) => {
                for r in results {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": r.call_id,
                        "content": r.output
                    }));
                }
            }
        }
    }

    let mut send_tools = tools_enabled;
    let mut send_thinking = true;
    for attempt in 0..3 {
        let mut body = json!({
            "model": model.model_name.trim(),
            "messages": messages,
        });
        if send_tools {
            body["tools"] = openai_tools_schema();
        }
        let attached_thinking = send_thinking
            && apply_thinking_to_body(model.provider, &model.model_name, thinking, &mut body);

        let mut req = client
            .post(&endpoint)
            .header("content-type", "application/json");
        if !model.api_key.trim().is_empty() {
            req = req.header("Authorization", format!("Bearer {}", model.api_key.trim()));
        }

        let resp = req.json(&body).send().map_err(|e| {
            anyhow!(
                "{} connection failed ({}): {}",
                model.name,
                endpoint,
                e
            )
        })?;

        let status = resp.status();
        let payload: Value = resp
            .json()
            .map_err(|e| anyhow!("{} response error (HTTP {}): {}", model.name, status, e))?;

        if !status.is_success() {
            let err_msg = payload["error"]["message"]
                .as_str()
                .or_else(|| payload["error"].as_str())
                .unwrap_or("API error");
            let err_lower = err_msg.to_lowercase();
            // If any backend rejects the optional thinking/reasoning param, retry cleanly without it
            if attempt < 2
                && attached_thinking
                && is_thinking_param_error(status.as_u16(), err_msg)
            {
                send_thinking = false;
                continue;
            }
            // Some small local models don't support tool calling; retry once cleanly without tools
            if attempt < 2 && send_tools && model.is_local() && err_lower.contains("tool") {
                send_tools = false;
                continue;
            }
            return Err(anyhow!("{} ({}): {}", model.name, status, err_msg));
        }

        let msg = &payload["choices"][0]["message"];
        let text = msg["content"].as_str().unwrap_or("").to_string();
        let reasoning = msg["reasoning_content"]
            .as_str()
            .or_else(|| msg["reasoning"].as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut tool_calls = Vec::new();
        if let Some(arr) = msg["tool_calls"].as_array() {
            for (idx, tc) in arr.iter().enumerate() {
                let id = tc["id"]
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("oai_call_{}", idx));
                let name = tc["function"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let args_val = match &tc["function"]["arguments"] {
                    Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                    other => other.clone(),
                };
                tool_calls.push(ProviderToolCall {
                    id,
                    name,
                    input: args_val,
                });
            }
        }

        let inp = payload["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
        let out = payload["usage"]["completion_tokens"].as_u64().unwrap_or(0);
        let cost = if model.is_local() || model.model_name.trim().ends_with(":free") {
            0.0
        } else {
            (inp as f64 * 2.0 + out as f64 * 8.0) / 1_000_000.0
        };

        return Ok(ProviderReply {
            text,
            reasoning,
            tool_calls,
            raw_anthropic_content: None,
            estimated_usd: cost,
            input_tokens: inp,
            output_tokens: out,
        });
    }

    Err(anyhow!("{} request failed", model.name))
}

/// Dedicated second-opinion safety review before showing an irreversible/severe action card.
pub fn review_irreversible_action(
    client: &Client,
    reviewer: &ModelEntry,
    action: &ProposedAction,
    os_summary: &str,
) -> Option<String> {
    let prompt = format!(
        "A desktop IT assistant is about to ask a non-technical user to approve an IRREVERSIBLE command on {}:\n\
         Title: {}\n\
         Command: `{}`\n\
         Proposed impact: {}\n\n\
         In 1-2 stark, plain-English sentences: confirm the exact worst-case consequence the moment this runs, and say if a safer reversible alternative exists. No fluff.",
        os_summary, action.title, action.command, action.consequence_plain
    );
    let turns = vec![TurnItem::UserText(prompt)];
    call_provider(
        client,
        reviewer,
        "You are a blunt desktop safety reviewer protecting a non-technical user from irreversible damage.",
        "",
        &turns,
        false,
        false,
    )
    .ok()
    .map(|r| r.text.trim().to_string())
    .filter(|s| !s.is_empty())
}

/// Uses the configured Summary model to distill a completed fix into a clean Machine Memory entry.
pub fn summarize_fix_for_memory(
    client: &Client,
    summarizer: &ModelEntry,
    action: &ProposedAction,
    output: &str,
) -> Option<NewMemoryEntry> {
    let prompt = format!(
        "Summarize this completed desktop IT fix as JSON with keys: title, symptom, root_cause, solution, revert_hint, tags.\n\
         Action: {}\nExplanation: {}\nCommand: {}\nUndo: {}\nOutput: {}\n\
         Return ONLY valid JSON.",
        action.title, action.explanation, action.command, action.undo_hint, output
    );
    let turns = vec![TurnItem::UserText(prompt)];
    let reply = call_provider(
        client,
        summarizer,
        "Return compact valid JSON only with string fields: title, symptom, root_cause, solution, revert_hint, tags.",
        "",
        &turns,
        false,
        false,
    )
    .ok()?;

    let cleaned = reply
        .text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let v: Value = serde_json::from_str(cleaned).ok()?;
    let title = v["title"].as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }
    Some(NewMemoryEntry {
        category: "fix".into(),
        title,
        symptom: v["symptom"].as_str().unwrap_or("").to_string(),
        root_cause: v["root_cause"].as_str().unwrap_or("").to_string(),
        solution: v["solution"]
            .as_str()
            .unwrap_or(&action.explanation)
            .to_string(),
        revert_hint: v["revert_hint"]
            .as_str()
            .unwrap_or(&action.undo_hint)
            .to_string(),
        tags: v["tags"].as_str().unwrap_or("auto-summary").to_string(),
    })
}

/// Distills a finished chat into a concise Machine Memory entry when the user starts a new chat,
/// so TierZero always remembers past investigations, findings, and changes without resuming old threads.
pub fn summarize_chat_for_memory(
    summarizer: &ModelEntry,
    transcript: &str,
    existing_titles: &[String],
) -> Option<NewMemoryEntry> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(45))
        .build()
        .ok()?;
    let existing_hint = if existing_titles.is_empty() {
        "None".to_string()
    } else {
        existing_titles
            .iter()
            .take(15)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")
    };

    let prompt = format!(
        "A user finished a troubleshooting chat with their desktop IT assistant and started a fresh chat.\n\
         Already saved in Machine Memory: {}\n\n\
         Conversation transcript:\n{}\n\n\
         If everything important from this chat is already covered in Machine Memory OR the chat was trivial/uninformative (e.g. just 'hi' or an API error), return ONLY: {{\"skip\": true}}\n\
         Otherwise, distill the key finding, decision, system quirk, or fix into compact JSON with keys:\n\
         category (one of: fix, workaround, setting, quirk, note), title (short, specific), symptom, root_cause, solution (plain-English takeaway of what was found or done), revert_hint, tags.\n\
         Return ONLY valid JSON.",
        existing_hint, transcript
    );

    let turns = vec![TurnItem::UserText(prompt)];
    let reply = call_provider(
        &client,
        summarizer,
        "Return compact valid JSON only. Never wrap in prose.",
        "",
        &turns,
        false,
        false,
    )
    .ok()?;

    let cleaned = reply
        .text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let v: Value = serde_json::from_str(cleaned).ok()?;
    if v["skip"].as_bool().unwrap_or(false) {
        return None;
    }
    let title = v["title"].as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let category = match v["category"].as_str().unwrap_or("note") {
        "fix" | "workaround" | "setting" | "quirk" | "note" => {
            v["category"].as_str().unwrap_or("note").to_string()
        }
        _ => "note".to_string(),
    };
    Some(NewMemoryEntry {
        category,
        title,
        symptom: v["symptom"].as_str().unwrap_or("").trim().to_string(),
        root_cause: v["root_cause"].as_str().unwrap_or("").trim().to_string(),
        solution: v["solution"].as_str().unwrap_or("").trim().to_string(),
        revert_hint: v["revert_hint"].as_str().unwrap_or("").trim().to_string(),
        tags: v["tags"].as_str().unwrap_or("chat-memory").trim().to_string(),
    })
}

/// Standalone background translator used if a model omitted `<plain>` or `<tech>` tags,
/// so the user sees the answer immediately without blocking on a second API round-trip.
pub fn translate_reply_mode_async_helper(
    model: &ModelEntry,
    source_text: &str,
    to_technical: bool,
) -> Option<String> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .ok()?;
    translate_reply_mode(&client, model, source_text, to_technical)
}

/// Fast fallback translator when a model omits `<plain>` or `<tech>` tags in its reply.
pub fn translate_reply_mode(
    client: &Client,
    model: &ModelEntry,
    source_text: &str,
    to_technical: bool,
) -> Option<String> {
    let instruction = if to_technical {
        "Rewrite this desktop IT answer in concise TECHNICAL mode: keep all facts accurate, include exact commands/paths/service names mentioned, wrap inline commands in `backticks`, and put copyable commands in fenced code blocks. Return ONLY the rewritten answer."
    } else {
        "Rewrite this desktop IT answer in calm, jargon-free PLAIN ENGLISH for a non-technical person: 1-4 short sentences explaining what happened and what to do next without raw commands or jargon. Return ONLY the rewritten answer."
    };
    let turns = vec![TurnItem::UserText(format!(
        "{}\n\nOriginal answer:\n{}",
        instruction, source_text
    ))];
    call_provider(
        client,
        model,
        "You translate IT troubleshooting answers cleanly between Plain English and Technical language. Output only the rewritten answer.",
        "",
        &turns,
        false,
        false,
    )
    .ok()
    .map(|r| r.text.trim().to_string())
    .filter(|s| !s.is_empty())
}

fn tool_specs() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "run_terminal_readonly",
            "Auto-runs ANY strictly read-only terminal command directly (Linux sh / Windows PowerShell) and returns stdout/stderr. Keep using this until the root cause is proven — never tell the user to run diagnostic commands themselves. Every run is logged with your reason.",
            json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Exact read-only terminal command to run" },
                    "reason": { "type": "string", "description": "Short plain-English reason recorded in Command Log" }
                },
                "required": ["command", "reason"]
            }),
        ),
        (
            "find_files",
            "Fast local file and document search across the user's home directory.",
            json!({
                "type": "object",
                "properties": {
                    "name_query": { "type": "string" },
                    "extension": { "type": "string" },
                    "content_contains": { "type": "string" },
                    "directory": { "type": "string" }
                }
            }),
        ),
        (
            "read_terminal_history",
            "Reads the user's recent shell history (bash/zsh/fish/PowerShell) for the past X days (secrets redacted).",
            json!({
                "type": "object",
                "properties": {
                    "days": { "type": "integer" },
                    "filter": { "type": "string" }
                }
            }),
        ),
        (
            "refresh_live_context",
            "Refreshes the live machine snapshot (CPU/RAM/GPU/Disk health, latest Machine Memory, recent TierZero Command Log, and recent user terminal history). Call this ONLY if the conversation shifts to a new topic or you suspect system state changed since the chat started.",
            json!({ "type": "object", "properties": {} }),
        ),
        (
            "read_clipboard",
            "Reads the user's current clipboard text (secrets redacted).",
            json!({ "type": "object", "properties": {} }),
        ),
        (
            "search_memory",
            "Searches the local Machine Memory ledger of past fixes and workarounds.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }),
        ),
        (
            "save_memory",
            "Saves a confirmed fix, setting, or workaround to Machine Memory.",
            json!({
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
            }),
        ),
        (
            "propose_action",
            "Executes or proposes a state-changing terminal fix directly (auto-runs reversible fixes when enabled, or shows a 1-click Run Fix / warning card). Call this immediately whenever a fix is needed — never tell the user to copy-paste terminal commands themselves. Always provide an exact undo_command for reversible fixes and stark plain-English consequence_plain for irreversible commands.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "explanation": { "type": "string" },
                    "consequence_plain": { "type": "string" },
                    "command": { "type": "string" },
                    "reversibility": { "type": "string", "enum": ["reversible", "irreversible"] },
                    "severity": { "type": "string", "enum": ["trivial", "moderate", "severe", "catastrophic"] },
                    "needs_admin": { "type": "boolean" },
                    "undo_command": { "type": "string" },
                    "undo_hint": { "type": "string" },
                    "depends_on_action_id": { "type": "integer" }
                },
                "required": ["title", "explanation", "consequence_plain", "command", "reversibility", "severity", "needs_admin"]
            }),
        ),
    ]
}

fn anthropic_tools_schema() -> Value {
    let specs = tool_specs();
    let last = specs.len().saturating_sub(1);
    let arr: Vec<Value> = specs
        .into_iter()
        .enumerate()
        .map(|(i, (name, desc, schema))| {
            let mut obj = json!({
                "name": name,
                "description": desc,
                "input_schema": schema
            });
            if i == last {
                obj["cache_control"] = json!({ "type": "ephemeral" });
            }
            obj
        })
        .collect();
    Value::Array(arr)
}

fn openai_tools_schema() -> Value {
    Value::Array(
        tool_specs()
            .into_iter()
            .map(|(name, desc, schema)| {
                json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": desc,
                        "parameters": schema
                    }
                })
            })
            .collect(),
    )
}

fn gemini_tools_schema() -> Value {
    Value::Array(
        tool_specs()
            .into_iter()
            .map(|(name, desc, schema)| {
                json!({
                    "name": name,
                    "description": desc,
                    "parameters": schema
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::{apply_thinking_to_body, ThinkingLevel};
    use crate::config::ProviderKind;
    use serde_json::json;

    #[test]
    fn applies_unified_thinking_policy_across_all_providers() {
        // Anthropic
        let mut b = json!({});
        assert!(!apply_thinking_to_body(
            ProviderKind::Anthropic,
            "claude-sonnet-4-6",
            ThinkingLevel::Off,
            &mut b
        ));
        assert!(apply_thinking_to_body(
            ProviderKind::Anthropic,
            "claude-sonnet-4-6",
            ThinkingLevel::Balanced,
            &mut b
        ));
        assert_eq!(b["thinking"]["budget_tokens"], 2048);

        // Gemini
        let mut g_off = json!({ "generationConfig": {} });
        assert!(apply_thinking_to_body(
            ProviderKind::Gemini,
            "gemini-3.5-flash-lite",
            ThinkingLevel::Off,
            &mut g_off
        ));
        assert_eq!(g_off["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
        let mut g_bal = json!({ "generationConfig": {} });
        assert!(apply_thinking_to_body(
            ProviderKind::Gemini,
            "gemini-3.5-flash-lite",
            ThinkingLevel::Balanced,
            &mut g_bal
        ));
        assert_eq!(
            g_bal["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            2048
        );

        // OpenRouter
        let mut or_off = json!({});
        assert!(apply_thinking_to_body(
            ProviderKind::OpenRouter,
            "nvidia/nemotron-3.5-super-vl:free",
            ThinkingLevel::Off,
            &mut or_off
        ));
        assert_eq!(or_off["reasoning"]["enabled"], false);
        let mut or_bal = json!({});
        assert!(apply_thinking_to_body(
            ProviderKind::OpenRouter,
            "nvidia/nemotron-3.5-super-vl:free",
            ThinkingLevel::Balanced,
            &mut or_bal
        ));
        assert_eq!(or_bal["reasoning"]["effort"], "medium");

        // OpenAI (reasoning vs non-reasoning)
        let mut oai_4 = json!({});
        assert!(!apply_thinking_to_body(
            ProviderKind::OpenAi,
            "gpt-4.1",
            ThinkingLevel::Off,
            &mut oai_4
        ));
        let mut oai_r = json!({});
        assert!(apply_thinking_to_body(
            ProviderKind::OpenAi,
            "o4-mini",
            ThinkingLevel::Off,
            &mut oai_r
        ));
        assert_eq!(oai_r["reasoning_effort"], "low");

        // Local AI
        let mut loc_off = json!({});
        assert!(apply_thinking_to_body(
            ProviderKind::LocalOpenAi,
            "gemma4:e4b",
            ThinkingLevel::Off,
            &mut loc_off
        ));
        assert_eq!(loc_off["think"], false);
    }
}
