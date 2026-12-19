use regex::Regex;
use std::sync::LazyLock;

struct SecretPattern {
    regex: Regex,
    replacement: &'static str,
}

static PATTERNS: LazyLock<Vec<SecretPattern>> = LazyLock::new(|| {
    let specs: &[(&str, &str)] = &[
        // PEM private key blocks
        (
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            "[REDACTED_PRIVATE_KEY]",
        ),
        // Anthropic API keys
        (r"sk-ant-[A-Za-z0-9_\-]{16,}", "[REDACTED_ANTHROPIC_KEY]"),
        // OpenAI / Stripe-style sk- keys
        (r"\bsk-[A-Za-z0-9_\-]{20,}\b", "[REDACTED_API_KEY]"),
        // GitHub tokens
        (
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
            "[REDACTED_GITHUB_TOKEN]",
        ),
        (
            r"\bgithub_pat_[A-Za-z0-9_]{20,}\b",
            "[REDACTED_GITHUB_TOKEN]",
        ),
        // AWS Access Key IDs
        (r"\bAKIA[0-9A-Z]{16}\b", "[REDACTED_AWS_KEY]"),
        // Google API keys (legacy AIza and 2026 AQ. auth keys)
        (r"\bAIza[0-9A-Za-z\-_]{30,}\b", "[REDACTED_GOOGLE_KEY]"),
        (r"\bAQ\.[0-9A-Za-z\-_.]{20,}\b", "[REDACTED_GOOGLE_KEY]"),
        // Slack tokens
        (
            r"\bxox[baprs]-[0-9A-Za-z\-]{10,}\b",
            "[REDACTED_SLACK_TOKEN]",
        ),
        // Bearer tokens & JWTs
        (
            r"(?i)\bBearer\s+[A-Za-z0-9\-._~+/]+=*",
            "Bearer [REDACTED_TOKEN]",
        ),
        (
            r"\beyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\b",
            "[REDACTED_JWT]",
        ),
        // Basic auth in URLs: https://user:pass@host
        (r"(https?://[^/\s:@]+):([^/\s@]+)@", "$1:[REDACTED]@"),
        // Common key=value secrets
        (
            r#"(?i)\b(password|passwd|pwd|secret|api_key|apikey|access_token|auth_token|client_secret|private_key)\s*([:=])\s*['"]?([^\s'",;}{]{4,})['"]?"#,
            "$1$2[REDACTED]",
        ),
    ];

    specs
        .iter()
        .filter_map(|(pat, rep)| {
            Regex::new(pat).ok().map(|regex| SecretPattern {
                regex,
                replacement: rep,
            })
        })
        .collect()
});

/// Scrubs credentials, API keys, tokens, and passwords from text.
/// Returns `(redacted_string, number_of_redactions)`.
pub fn redact_secrets(input: &str) -> (String, usize) {
    let mut current = input.to_string();
    let mut total = 0usize;

    for pat in PATTERNS.iter() {
        let count = pat.regex.find_iter(&current).count();
        if count > 0 {
            total += count;
            current = pat.regex.replace_all(&current, pat.replacement).into_owned();
        }
    }

    (current, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_keys_and_passwords() {
        let sample = "ANTHROPIC_API_KEY=sk-ant-api03-1234567890abcdef1234567890\n\
                      Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abcdefghijk.lmnopqrstuv\n\
                      db_url=https://admin:supersecret99@db.example.com/app\n\
                      password=mySecretPassword123";
        let (clean, count) = redact_secrets(sample);
        assert!(count >= 4);
        assert!(!clean.contains("1234567890abcdef"));
        assert!(!clean.contains("supersecret99"));
        assert!(!clean.contains("mySecretPassword123"));
        assert!(clean.contains("[REDACTED"));
    }
}
