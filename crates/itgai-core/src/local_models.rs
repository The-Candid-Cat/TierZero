use crate::config::ProviderKind;
use reqwest::blocking::Client;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct LocalDiscoveryResult {
    pub resolved_base_url: String,
    pub server_label: String,
    pub models: Vec<String>,
    pub status: String,
}

/// Resolves `"default"` (or empty) to the first reachable local AI server
/// (OLLAMA_HOST -> Ollama :11434 -> LM Studio :1234 -> llama-server :8080),
/// or queries a user-supplied custom URL directly.
pub fn discover_local_models(url_input: &str) -> LocalDiscoveryResult {
    let client = Client::builder()
        .connect_timeout(Duration::from_millis(600))
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| Client::new());

    let trimmed = url_input.trim();
    let is_default = trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.to_lowercase().starts_with("default ");

    let mut candidates: Vec<(String, String)> = Vec::new();
    if is_default {
        if let Ok(env_host) = std::env::var("OLLAMA_HOST") {
            let norm = normalize_base_url(&env_host);
            if !norm.is_empty() {
                candidates.push((norm, "Ollama (OLLAMA_HOST)".into()));
            }
        }
        candidates.push(("http://127.0.0.1:11434".into(), "Ollama".into()));
        candidates.push(("http://127.0.0.1:1234".into(), "LM Studio".into()));
        candidates.push(("http://127.0.0.1:8080".into(), "llama.cpp".into()));
    } else {
        candidates.push((normalize_base_url(trimmed), "Custom Local Server".into()));
    }

    for (base, label) in candidates {
        // 1. Try Ollama /api/tags
        let ollama_url = format!("{}/api/tags", base.trim_end_matches("/v1"));
        if let Ok(resp) = client.get(&ollama_url).send() {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>() {
                    if let Some(arr) = val["models"].as_array() {
                        let names: Vec<String> = arr
                            .iter()
                            .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
                            .collect();
                        let status = if names.is_empty() {
                            format!("Found {} at {} (no models downloaded yet)", label, base)
                        } else {
                            format!("Found {} model(s) on {} ({})", names.len(), label, base)
                        };
                        return LocalDiscoveryResult {
                            resolved_base_url: format!("{}/v1", base.trim_end_matches("/v1")),
                            server_label: label,
                            models: names,
                            status,
                        };
                    }
                }
            }
        }

        // 2. Try OpenAI-compatible /v1/models (LM Studio, llama-server, vLLM, Ollama v1)
        let v1_base = if base.ends_with("/v1") {
            base.clone()
        } else {
            format!("{}/v1", base)
        };
        let models_url = format!("{}/models", v1_base);
        if let Ok(resp) = client.get(&models_url).send() {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>() {
                    if let Some(arr) = val["data"].as_array() {
                        let names: Vec<String> = arr
                            .iter()
                            .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                            .collect();
                        let status = if names.is_empty() {
                            format!("Connected to {} at {} (load a model first)", label, base)
                        } else {
                            format!("Found {} model(s) on {} ({})", names.len(), label, base)
                        };
                        return LocalDiscoveryResult {
                            resolved_base_url: v1_base,
                            server_label: label,
                            models: names,
                            status,
                        };
                    }
                }
            }
        }
    }

    LocalDiscoveryResult {
        resolved_base_url: "http://127.0.0.1:11434/v1".into(),
        server_label: "Not detected".into(),
        models: Vec::new(),
        status: if is_default {
            "No running Ollama / LM Studio found on default ports. Start one or enter a custom URL."
                .into()
        } else {
            format!("Could not connect to {}. Check that the server is running.", trimmed)
        },
    }
}

/// Resolves a stored `base_url` (which may be `"default"`) into a concrete OpenAI-compatible `/v1` base URL.
pub fn resolve_local_v1_url(stored_url: &str) -> String {
    let trimmed = stored_url.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.to_lowercase().starts_with("default ")
    {
        let disc = discover_local_models("default");
        disc.resolved_base_url
    } else {
        let norm = normalize_base_url(trimmed);
        if norm.ends_with("/v1") {
            norm
        } else {
            format!("{}/v1", norm)
        }
    }
}

/// Queries the provider's live `/models` endpoint using the user's API key so we always
/// pick an actually available, non-deprecated model for that specific account — never stale defaults!
pub fn fetch_provider_models(provider: ProviderKind, api_key: &str) -> Vec<String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Vec::new();
    }
    let client = Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| Client::new());

    match provider {
        ProviderKind::Gemini => fetch_gemini_live(&client, key),
        ProviderKind::Anthropic => fetch_anthropic_live(&client, key),
        ProviderKind::OpenAi => fetch_openai_live(&client, key),
        ProviderKind::OpenRouter => fetch_openrouter_live(&client, key),
        ProviderKind::LocalOpenAi => Vec::new(),
    }
}

fn fetch_gemini_live(client: &Client, key: &str) -> Vec<String> {
    let Ok(resp) = client
        .get("https://generativelanguage.googleapis.com/v1beta/models")
        .header("x-goog-api-key", key)
        .send()
    else {
        return Vec::new();
    };
    let Ok(val) = resp.json::<Value>() else {
        return Vec::new();
    };
    let mut models: Vec<String> = val["models"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|m| {
                    m["supportedGenerationMethods"]
                        .as_array()
                        .map(|ms| ms.iter().any(|x| x.as_str() == Some("generateContent")))
                        .unwrap_or(false)
                })
                .filter_map(|m| {
                    m["name"]
                        .as_str()
                        .map(|n| n.trim_start_matches("models/").to_string())
                })
                .filter(|n| {
                    let l = n.to_lowercase();
                    l.starts_with("gemini-")
                        && !l.contains("embedding")
                        && !l.contains("aqa")
                        && !l.contains("tts")
                        && !l.contains("image")
                        && !l.contains("vision")
                        && !l.contains("robotics")
                        && !l.contains("computer-use")
                        && !l.contains("1.0")
                        && !l.contains("1.5")
                        && !l.contains("2.0")
                })
                .collect()
        })
        .unwrap_or_default();

    // Sort newest first; return full catalog so live search in the UI finds any model
    models.sort_by(|a, b| score_gemini_model(b).cmp(&score_gemini_model(a)));
    models
}

fn score_gemini_model(name: &str) -> (u32, u32, u32) {
    let l = name.to_lowercase();
    let mut major = 0u32;
    let mut minor = 0u32;
    if let Some(rest) = l.strip_prefix("gemini-") {
        let ver_part = rest.split('-').next().unwrap_or("");
        let mut nums = ver_part.split('.');
        major = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        minor = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    }
    // Always rank newest flagship/balanced models first (paid users get top models by default;
    // runtime fallback only steps down if a key actually returns `limit: 0` or `503`).
    let tier = if l.contains("flash") && !l.contains("lite") && !l.contains("exp") {
        80
    } else if l.contains("pro") || l.contains("neon") || l.contains("carbon") || l.contains("helium") {
        75
    } else if l.contains("hydrogen") {
        70
    } else if l.contains("flash-lite") {
        60
    } else {
        20
    };
    let stable_bonus = if l.contains("preview") || l.contains("exp") {
        0
    } else {
        10
    };
    (major * 100 + minor, tier, stable_bonus)
}

fn fetch_anthropic_live(client: &Client, key: &str) -> Vec<String> {
    let Ok(resp) = client
        .get("https://api.anthropic.com/v1/models")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .send()
    else {
        return Vec::new();
    };
    let Ok(val) = resp.json::<Value>() else {
        return Vec::new();
    };
    let mut models: Vec<String> = val["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    models.sort_by_key(|m| {
        if m.contains("sonnet") {
            0
        } else if m.contains("haiku") {
            1
        } else {
            2
        }
    });
    models
}

fn fetch_openai_live(client: &Client, key: &str) -> Vec<String> {
    let Ok(resp) = client
        .get("https://api.openai.com/v1/models")
        .header("Authorization", format!("Bearer {}", key))
        .send()
    else {
        return Vec::new();
    };
    let Ok(val) = resp.json::<Value>() else {
        return Vec::new();
    };
    let mut models: Vec<(i64, String)> = val["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let id = m["id"].as_str()?.to_string();
                    let l = id.to_lowercase();
                    let ok = (l.starts_with("gpt-") || l.starts_with("o3") || l.starts_with("o4"))
                        && !l.contains("audio")
                        && !l.contains("realtime")
                        && !l.contains("tts")
                        && !l.contains("transcribe")
                        && !l.contains("image")
                        && !l.contains("search")
                        && !l.contains("instruct");
                    if ok {
                        let created = m["created"].as_i64().unwrap_or(0);
                        Some((created, id))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| b.0.cmp(&a.0));
    models.into_iter().map(|(_, id)| id).collect()
}

fn fetch_openrouter_live(client: &Client, key: &str) -> Vec<String> {
    let Ok(resp) = client
        .get("https://openrouter.ai/api/v1/models")
        .header("Authorization", format!("Bearer {}", key))
        .send()
    else {
        return Vec::new();
    };
    let Ok(val) = resp.json::<Value>() else {
        return Vec::new();
    };
    let mut models: Vec<String> = val["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    // Put popular flagship & :free models at the top for empty-search quick-picks;
    // keep the entire catalog searchable!
    models.sort_by_key(|id| {
        let l = id.to_lowercase();
        if l.starts_with("anthropic/claude-sonnet") || l.starts_with("anthropic/claude-haiku") {
            0
        } else if l.starts_with("google/gemini-") && l.ends_with(":free") {
            1
        } else if l.starts_with("openai/gpt-4") || l.starts_with("openai/gpt-5") {
            2
        } else if l.ends_with(":free") {
            3
        } else if l.starts_with("anthropic/")
            || l.starts_with("google/")
            || l.starts_with("openai/")
            || l.starts_with("deepseek/")
            || l.starts_with("qwen/")
        {
            4
        } else {
            5
        }
    });
    models
}

pub fn normalize_base_url(raw: &str) -> String {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return String::new();
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        s.to_string()
    } else {
        format!("http://{}", s)
    }
}
