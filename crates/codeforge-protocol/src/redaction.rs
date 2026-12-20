use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

const MASK: &str = "[REDACTED]";
const KEYS: &str = "authorization|proxy[-_]?authorization|password|passwd|pwd|token|access[-_]?token|refresh[-_]?token|(?:x[-_]?)?api[-_]?key|client[-_]?secret|secret|cookie|set[-_]?cookie|aws[-_]?access[-_]?key[-_]?id|aws[-_]?secret[-_]?access[-_]?key|aws[-_]?session[-_]?token";
static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?s)-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----.*?(?:-----END (?:[A-Z0-9]+ )*PRIVATE KEY-----|$)".to_owned(),
        r"\b(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-(?:proj-)?[A-Za-z0-9_-]{20,}|(?:AKIA|ASIA)[A-Z0-9]{16})\b".to_owned(),
        r"(?i)\b(?:Bearer|Basic)[ \t]+[A-Za-z0-9._~+/=-]+".to_owned(),
        r"(?im)\b(?:Cookie|Set-Cookie)[ \t]*:[^\r\n]+".to_owned(),
        r#"(?i)\b[a-z][a-z0-9+.-]*://[^/\s@"']+@"#.to_owned(),
        format!(r#"(?im)(?:["']?\b(?:[a-z][a-z0-9]*[-_])*(?:{KEYS})["']?[ \t]*[:=][ \t]*|--(?:[a-z][a-z0-9]*[-_])*(?:{KEYS})[ \t]+)(?:"(?:\\[^\r\n]|[^"\\\r\n])*(?:"|$)|'(?:\\[^\r\n]|[^'\\\r\n])*(?:'|$)|[^\s,;"'}}]+)"#),
    ]
    .into_iter()
    .map(|pattern| Regex::new(&pattern).expect("constant credential pattern"))
    .collect()
});

fn credential_key(key: &str) -> bool {
    let normalized = key
        .trim_start_matches('-')
        .to_ascii_lowercase()
        .replace(['-', '_'], "");
    if ["token", "password", "apikey", "secret", "secretaccesskey"]
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
    {
        return true;
    }
    matches!(
        normalized.as_str(),
        "authorization"
            | "proxyauthorization"
            | "password"
            | "passwd"
            | "pwd"
            | "token"
            | "cookie"
            | "setcookie"
            | "xapikey"
            | "accesstoken"
            | "refreshtoken"
            | "apikey"
            | "clientsecret"
            | "secret"
            | "awsaccesskeyid"
            | "awssecretaccesskey"
            | "awssessiontoken"
            | "credentials"
    )
}

fn identity_key(key: &str) -> bool {
    key == "id"
        || key.ends_with("_id")
        || key.ends_with("_hash")
        || key == "sha256"
        || matches!(
            key,
            "root"
                | "repository"
                | "workspace_root"
                | "root_canonical"
                | "path"
                | "relative_path"
                | "cwd"
                | "file"
                | "written_as"
        )
}

/// Project a copy at a display boundary. Callers retain their original value
/// for verification, hashes, undo and other internal decisions.
pub fn display_value(value: &impl serde::Serialize) -> serde_json::Result<Value> {
    let mut copy = serde_json::to_value(value)?;
    CredentialRedactor::default().value(&mut copy);
    Ok(copy)
}

pub fn display_text(text: &str) -> String {
    CredentialRedactor::default().text(text)
}

#[derive(Default)]
pub struct CredentialRedactor {
    known: Vec<String>,
    scanned_bytes: u64,
    replacements: u64,
}

impl CredentialRedactor {
    pub fn from_arguments(arguments: &Value) -> Self {
        let mut redactor = Self::default();
        redactor.learn_value(arguments);
        redactor
    }

    pub fn from_command(
        command: &[String],
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Self {
        let mut redactor = Self::default();
        redactor.learn_command(command);
        for (key, value) in environment {
            if credential_key(key) {
                redactor.remember(value);
            }
        }
        redactor
    }

    fn remember(&mut self, value: &str) {
        if !value.is_empty() && value != MASK && !self.known.iter().any(|known| known == value) {
            self.known.push(value.to_owned());
            let encoded = serde_json::to_string(value).expect("string serialization");
            let escaped = &encoded[1..encoded.len() - 1];
            if escaped != value && !self.known.iter().any(|known| known == escaped) {
                self.known.push(escaped.to_owned());
            }
            self.known
                .sort_by_key(|value| std::cmp::Reverse(value.len()));
        }
    }

    fn learn_command(&mut self, command: &[String]) {
        let mut credential = false;
        for argument in command {
            if credential {
                self.remember(argument);
                credential = false;
            } else if let Some((key, value)) = argument.split_once('=') {
                if credential_key(key) {
                    self.remember(value);
                }
            } else {
                credential = credential_key(argument);
            }
        }
    }

    fn remember_value(&mut self, value: &Value) {
        match value {
            Value::String(value) => self.remember(value),
            Value::Number(value) => self.remember(&value.to_string()),
            Value::Array(values) => values.iter().for_each(|value| self.remember_value(value)),
            Value::Object(values) => values.values().for_each(|value| self.remember_value(value)),
            _ => {}
        }
    }

    fn learn_value(&mut self, value: &Value) {
        match value {
            Value::Object(values) => {
                for (key, value) in values {
                    if credential_key(key) {
                        self.remember_value(value);
                    } else if matches!(key.as_str(), "args" | "command")
                        && let Some(args) = value.as_array()
                    {
                        self.learn_command(
                            &args
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>(),
                        );
                    }
                    self.learn_value(value);
                }
            }
            Value::Array(values) => values.iter().for_each(|value| self.learn_value(value)),
            _ => {}
        }
    }

    pub fn text(&mut self, input: &str) -> String {
        self.scanned_bytes += input.len() as u64;
        // Mark ranges on the original bytes only. Never treat the mask as a
        // second credential when the input includes short, overlapping secrets.
        let mut masked = vec![false; input.len()];
        for value in &self.known {
            for (offset, hit) in input.match_indices(value) {
                masked[offset..offset + hit.len()].fill(true);
            }
        }
        for rule in RULES.iter() {
            for hit in rule.find_iter(input) {
                masked[hit.range()].fill(true);
            }
        }
        let mut output = String::with_capacity(input.len());
        let mut active = false;
        for (offset, ch) in input.char_indices() {
            if !masked[offset] {
                output.push(ch);
            } else if !active {
                output.push_str(MASK);
                self.replacements += 1;
            }
            active = masked[offset];
        }
        output
    }

    pub fn command(&mut self, command: &[String]) -> Vec<String> {
        self.learn_command(command);
        let mut credential = false;
        command
            .iter()
            .map(|argument| {
                if credential {
                    credential = false;
                    self.scanned_bytes += argument.len() as u64;
                    self.replacements += 1;
                    MASK.to_owned()
                } else if let Some((key, value)) = argument.split_once('=') {
                    if credential_key(key) {
                        self.scanned_bytes += value.len() as u64;
                        self.replacements += 1;
                        format!("{key}={MASK}")
                    } else {
                        self.text(argument)
                    }
                } else {
                    credential = credential_key(argument);
                    if credential {
                        argument.clone()
                    } else {
                        self.text(argument)
                    }
                }
            })
            .collect()
    }

    pub fn value(&mut self, value: &mut Value) {
        self.learn_value(value);
        self.project(value);
    }

    fn project(&mut self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.text(text),
            Value::Array(values) => values.iter_mut().for_each(|value| self.project(value)),
            Value::Object(values) => {
                for (key, value) in values {
                    if credential_key(key) && !value.is_null() {
                        self.scanned_bytes += value.to_string().len() as u64;
                        self.replacements += 1;
                        *value = Value::String(MASK.to_owned());
                    } else if matches!(key.as_str(), "args" | "command") && value.is_array() {
                        let args = value.as_array().unwrap();
                        if args.iter().all(Value::is_string) {
                            *value = json!(
                                self.command(
                                    &args
                                        .iter()
                                        .map(|arg| arg.as_str().unwrap().to_owned())
                                        .collect::<Vec<_>>()
                                )
                            );
                        } else {
                            self.project(value);
                        }
                    } else if key == "status"
                        && value.as_str().is_some_and(|v| {
                            matches!(
                                v,
                                "passed"
                                    | "failed"
                                    | "skipped"
                                    | "unavailable"
                                    | "cancelled"
                                    | "not_run"
                                    | "timeout"
                            )
                        })
                    {
                        // Closed protocol states are structural values, never free-form messages.
                        continue;
                    } else if !identity_key(key) || value.is_array() || value.is_object() {
                        self.project(value);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn metadata(&self) -> Value {
        json!({
            "applied": true,
            "rules": ["explicit_credential_fields", "credential_argv", "known_credential_values", "authorization_carriers", "url_userinfo", "common_token_prefixes", "private_key_blocks"],
            "scanned_bytes": self.scanned_bytes,
            "replacements": self.replacements,
            "identity": "new output hashes bind post-redaction bytes; internal execution digests and public correlation identities are distinct",
            "note": "bounded credential projection, not all-secret detection; structural identities and paths, raw execution, transactions and historical artifacts are unchanged",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_secrets_cannot_change_verification_states() {
        let mut v = json!({"args":["--token","passed"],"status":"passed","message":"passed"});
        CredentialRedactor::default().value(&mut v);
        assert_eq!(v["status"], "passed");
        assert_eq!(v["message"], MASK);
    }

    #[test]
    fn masks_are_never_expanded_by_subsequent_known_values() {
        let mut redactor = CredentialRedactor::default();
        for value in ["D", "E", "A", "C", "T", "R", "🔒"] {
            redactor.remember(value);
        }
        assert_eq!(redactor.text(&"D🔒".repeat(65536)), MASK);
    }

    #[test]
    fn display_boundaries_leave_original_records_intact() {
        let raw = json!({"command":["check","--token","synthetic-example"],
            "echo":"synthetic-example","files":[{"before":"password=sample-only"}]});
        let copy = display_value(&raw).unwrap();
        assert!(!copy.to_string().contains("synthetic-example"));
        assert!(!copy.to_string().contains("sample-only"));
        assert_eq!(raw["command"][2], "synthetic-example");
    }

    #[test]
    fn structured_identity_cannot_hide_credential_fields() {
        let mut data = json!({"path":{"password":"synthetic"},"other_id":[{"token":"synthetic"}]});
        CredentialRedactor::default().value(&mut data);
        assert_eq!(data["path"]["password"], MASK);
        assert_eq!(data["other_id"][0]["token"], MASK);
    }

    #[test]
    fn redaction_explicit_fields_commands_and_known_echoes() {
        let args = vec![
            "runner".to_owned(),
            "--password".to_owned(),
            "synthetic pass with spaces".to_owned(),
            "--token=synthetic-token".to_owned(),
            "--verbose".to_owned(),
        ];
        let env = [("API_KEY".to_owned(), "synthetic-env-value".to_owned())].into();
        let mut redactor = CredentialRedactor::from_command(&args, &env);
        assert_eq!(
            redactor.command(&args),
            [
                "runner",
                "--password",
                MASK,
                "--token=[REDACTED]",
                "--verbose"
            ]
        );
        assert_eq!(
            redactor.text("failure: synthetic-env-value synthetic-token"),
            "failure: [REDACTED] [REDACTED]"
        );
        assert_eq!(args[2], "synthetic pass with spaces");
        let mut value = json!({"nested":{"api_key":"synthetic-key"},"message":"synthetic-key echoed","plan_hash":"synthetic-key","path":"synthetic-key"});
        redactor.value(&mut value);
        assert_eq!(value["nested"]["api_key"], MASK);
        assert_eq!(value["message"], "[REDACTED] echoed");
        assert_eq!(value["plan_hash"], "synthetic-key");
        assert_eq!(value["path"], "synthetic-key");
    }

    #[test]
    fn redaction_escaped_unicode_nested_credentials_and_request_isolation() {
        let mut value = json!({
            "nested": {"custom_secret": "合成\\\"凭据", "password": 7319},
            "message": "合成\\\"凭据 合成\\\"凭据 7319",
            "path": "src/7319.rs", "transaction_id": "7319", "sha256": "7319",
        });
        let mut redactor = CredentialRedactor::from_arguments(&value);
        redactor.value(&mut value);
        assert_eq!(value["nested"]["custom_secret"], MASK);
        assert_eq!(value["nested"]["password"], MASK);
        assert_eq!(value["message"], "[REDACTED] [REDACTED] [REDACTED]");
        assert_eq!(value["path"], "src/7319.rs");
        assert_eq!(value["transaction_id"], "7319");
        assert_eq!(value["sha256"], "7319");
        assert_eq!(CredentialRedactor::default().text("7319"), "7319");
        let escaped = serde_json::to_string("合成\\\"凭据").unwrap();
        assert_eq!(redactor.text(&escaped), format!("\"{MASK}\""));
        for text in [
            r#"password="synthetic\"tail" useful"#,
            r#"--api-key='synthetic\'tail' useful"#,
            "password=\"synthetic unfinished",
        ] {
            assert!(!CredentialRedactor::default().text(text).contains("tail"));
            assert!(
                !CredentialRedactor::default()
                    .text(text)
                    .contains("unfinished")
            );
        }
    }

    #[test]
    fn redaction_argv_spellings_keep_execution_inputs() {
        for flag in [
            "--password",
            "--api-key",
            "--custom-secret",
            "--access_token",
        ] {
            let args = vec![
                "runner".to_owned(),
                flag.to_owned(),
                "合成 value".to_owned(),
            ];
            let mut redactor = CredentialRedactor::default();
            assert_eq!(redactor.command(&args), ["runner", flag, MASK]);
            assert_eq!(
                redactor.text("合成 value twice 合成 value"),
                "[REDACTED] twice [REDACTED]"
            );
            assert_eq!(args[2], "合成 value");
            let args = vec!["runner".to_owned(), format!("{flag}=合成 value")];
            assert_eq!(redactor.command(&args)[1], format!("{flag}={MASK}"));
        }
    }

    #[test]
    fn redaction_common_carriers_and_explicit_limits() {
        let mut redactor = CredentialRedactor::default();
        for input in [
            "Authorization: Bearer syntheticBearer",
            "password=\"synthetic pass\"",
            "https://synthetic:password@example.invalid/path",
            "Cookie: synthetic=one; session=synthetic-two",
            "OPENAI_API_KEY=synthetic-provider-key",
            "-----BEGIN PRIVATE KEY-----\nsynthetic\n-----END PRIVATE KEY-----",
        ] {
            assert!(!redactor.text(input).contains("synthetic"));
        }
        for prefix in ["ghp_", "github_pat_", "sk-proj-"] {
            assert_eq!(redactor.text(&format!("{prefix}{}", "x".repeat(24))), MASK);
        }
        assert_eq!(
            redactor.text("exit code 7: syntax error"),
            "exit code 7: syntax error"
        );
        assert_eq!(
            redactor.text("unlabelled custom secret material"),
            "unlabelled custom secret material"
        );
        assert!(redactor.metadata()["replacements"].as_u64().unwrap() > 0);
    }
}
