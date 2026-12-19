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

/// Fetches live Gemini model IDs for a given Gemini API key (supports both AIza and AQ. keys).
pub fn fetch_gemini_models(api_key: &str) -> Vec<String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| Client::new());
    let Ok(resp) = client
        .get("https://generativelanguage.googleapis.com/v1beta/models")
        .header("x-goog-api-key", api_key.trim())
        .send()
    else {
        return Vec::new();
    };
    let Ok(val) = resp.json::<Value>() else {
        return Vec::new();
    };
    val["models"]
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
                .filter(|n| n.starts_with("gemini-"))
                .take(12)
                .collect()
        })
        .unwrap_or_default()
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
