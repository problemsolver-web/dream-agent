//! `dream-providers` — System 1, multi-model support.
//!
//! Dream Agent is provider-independent by design: it does **not** train
//! a model and does not depend on any single provider. A [`Provider`] is
//! anything that can complete a chat. Adapters in this crate:
//!
//! * `demo` — offline, deterministic, no key. Used for tests, CI and
//!   `dream run` without a key.
//! * OpenAI-compatible (`openai`, `deepseek`, `mistral`, `qwen`, `groq`,
//!   `openrouter`, `compatible`) — `POST {base}/chat/completions`.
//! * `anthropic` — `POST https://api.anthropic.com/v1/messages`.
//! * `google` (Gemini) — `POST .../v1beta/models/{model}:generateContent`.
//! * `ollama` — local, `POST http://127.0.0.1:11434/api/chat`, no key.
//!
//! API keys are read from environment variables only — never from code
//! or config files. Endpoints above are the providers' documented
//! public endpoints as of Nov 2026; if a provider changes its API, only
//! the adapter's request/response code changes, not the rest of the agent.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn user(content: &str) -> Self {
        Self {
            role: "user".to_string(),
            content: content.to_string(),
        }
    }
    pub fn system(content: &str) -> Self {
        Self {
            role: "system".to_string(),
            content: content.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub model: String,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    /// Ask the model for JSON output (OpenAI-compatible + Ollama only;
    /// other adapters ignore it and the caller validates the JSON).
    #[serde(default)]
    pub json_mode: bool,
}

fn default_temperature() -> f32 {
    0.7
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub text: String,
    pub model: String,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub finish_reason: Option<String>,
}

/// Anything that can complete a chat. Implementations must be `Send +
/// Sync` so the runtime can call them from `spawn_blocking`.
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse>;
    /// Does this provider run on this machine (no data leaves it)?
    fn is_local(&self) -> bool {
        false
    }
}

/// Which adapter to build, and where its key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Demo,
    OpenAi,
    Anthropic,
    Google,
    DeepSeek,
    Mistral,
    Qwen,
    Groq,
    OpenRouter,
    Ollama,
    Compatible,
}

impl ProviderKind {
    pub fn from_id(id: &str) -> Option<Self> {
        match id.to_ascii_lowercase().as_str() {
            "demo" => Some(ProviderKind::Demo),
            "openai" => Some(ProviderKind::OpenAi),
            "anthropic" => Some(ProviderKind::Anthropic),
            "google" | "gemini" => Some(ProviderKind::Google),
            "deepseek" => Some(ProviderKind::DeepSeek),
            "mistral" => Some(ProviderKind::Mistral),
            "qwen" => Some(ProviderKind::Qwen),
            "groq" => Some(ProviderKind::Groq),
            "openrouter" => Some(ProviderKind::OpenRouter),
            "ollama" => Some(ProviderKind::Ollama),
            "compatible" => Some(ProviderKind::Compatible),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            ProviderKind::Demo => "demo",
            ProviderKind::OpenAi => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Google => "google",
            ProviderKind::DeepSeek => "deepseek",
            ProviderKind::Mistral => "mistral",
            ProviderKind::Qwen => "qwen",
            ProviderKind::Groq => "groq",
            ProviderKind::OpenRouter => "openrouter",
            ProviderKind::Ollama => "ollama",
            ProviderKind::Compatible => "compatible",
        }
    }

    /// Environment variable holding the API key, if any.
    pub fn api_key_env(self) -> Option<&'static str> {
        match self {
            ProviderKind::Demo | ProviderKind::Ollama => None,
            ProviderKind::OpenAi => Some("OPENAI_API_KEY"),
            ProviderKind::Anthropic => Some("ANTHROPIC_API_KEY"),
            ProviderKind::Google => Some("GOOGLE_API_KEY"),
            ProviderKind::DeepSeek => Some("DEEPSEEK_API_KEY"),
            ProviderKind::Mistral => Some("MISTRAL_API_KEY"),
            ProviderKind::Qwen => Some("DASHSCOPE_API_KEY"),
            ProviderKind::Groq => Some("GROQ_API_KEY"),
            ProviderKind::OpenRouter => Some("OPENROUTER_API_KEY"),
            ProviderKind::Compatible => Some("COMPATIBLE_API_KEY"),
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            ProviderKind::Demo => "demo-1",
            ProviderKind::OpenAi => "gpt-5.1",
            ProviderKind::Anthropic => "claude-opus-4-5",
            ProviderKind::Google => "gemini-3-pro",
            ProviderKind::DeepSeek => "deepseek-chat",
            ProviderKind::Mistral => "mistral-large-latest",
            ProviderKind::Qwen => "qwen3-max",
            ProviderKind::Groq => "llama-3.3-70b-versatile",
            ProviderKind::OpenRouter => "openrouter/auto",
            ProviderKind::Ollama => "llama3.1",
            ProviderKind::Compatible => "default",
        }
    }

    /// Base URL for OpenAI-compatible chat completions, if applicable.
    pub fn openai_compatible_base(self) -> Option<&'static str> {
        match self {
            ProviderKind::OpenAi => Some("https://api.openai.com/v1"),
            ProviderKind::DeepSeek => Some("https://api.deepseek.com/v1"),
            ProviderKind::Mistral => Some("https://api.mistral.ai/v1"),
            ProviderKind::Qwen => Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
            ProviderKind::Groq => Some("https://api.groq.com/openai/v1"),
            ProviderKind::OpenRouter => Some("https://openrouter.ai/api/v1"),
            ProviderKind::Compatible => Some("https://api.example.com/v1"),
            _ => None,
        }
    }
}

/// Deterministic offline provider. No network, no key. Used for tests,
/// CI, and running the agent loop end-to-end without a provider.
pub struct DemoProvider;

impl Provider for DemoProvider {
    fn id(&self) -> &str {
        "demo"
    }
    fn display_name(&self) -> &str {
        "Demo (offline)"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let last = request
            .messages
            .last()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let text = if last.to_lowercase().contains("plan") {
            "Demo plan: 1) understand the goal, 2) break it into steps, 3) execute each step, 4) verify the result with evidence, 5) report.".to_string()
        } else if last.trim().is_empty() {
            "Hello. I am the Dream Agent demo provider. Give me a goal and I will plan it."
                .to_string()
        } else {
            format!(
                "Demo response to: {}. (Demo provider: no real model is called. Set a provider API key to use a real model.)",
                last.chars().take(200).collect::<String>()
            )
        };
        Ok(ChatResponse {
            text,
            model: "demo-1".to_string(),
            input_tokens: Some(0),
            output_tokens: Some(0),
            finish_reason: Some("stop".to_string()),
        })
    }
}

/// HTTP provider backed by `ureq`. One struct covers all HTTP adapters;
/// the kind selects endpoint, headers and body shape.
pub struct HttpProvider {
    pub kind: ProviderKind,
    pub model: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub timeout_secs: u64,
}

impl HttpProvider {
    /// Build from environment: reads the kind's API key env var.
    /// Returns an error if a key is required and missing — the caller
    /// then falls back to the next provider in the chain.
    pub fn from_env(kind: ProviderKind, model: Option<String>) -> Result<Self> {
        let api_key = match kind.api_key_env() {
            Some(env) => {
                let key = std::env::var(env)
                    .with_context(|| format!("{} is not set (required for {})", env, kind.id()))?;
                if key.trim().is_empty() {
                    return Err(anyhow::anyhow!(
                        "{} is set but empty (required for {})",
                        env,
                        kind.id()
                    ));
                }
                Some(key)
            }
            None => None,
        };
        Ok(Self::new(
            kind,
            model.unwrap_or_else(|| kind.default_model().to_string()),
            api_key,
        ))
    }

    pub fn new(kind: ProviderKind, model: String, api_key: Option<String>) -> Self {
        let base_url = match kind {
            ProviderKind::Ollama => "http://127.0.0.1:11434".to_string(),
            ProviderKind::Anthropic => "https://api.anthropic.com".to_string(),
            ProviderKind::Google => "https://generativelanguage.googleapis.com".to_string(),
            _ => kind
                .openai_compatible_base()
                .unwrap_or("https://api.example.com/v1")
                .to_string(),
        };
        Self {
            kind,
            model,
            base_url,
            api_key,
            timeout_secs: 120,
        }
    }

    fn auth_header(&self) -> Option<(String, String)> {
        match self.kind {
            ProviderKind::Anthropic => self.api_key.clone().map(|k| ("x-api-key".into(), k)),
            // Gemini authenticates with x-goog-api-key; returning None
            // here meant every Google request went out unauthenticated.
            ProviderKind::Google => self.api_key.clone().map(|k| ("x-goog-api-key".into(), k)),
            ProviderKind::Ollama | ProviderKind::Demo => None,
            _ => self
                .api_key
                .clone()
                .map(|k| ("Authorization".into(), format!("Bearer {}", k))),
        }
    }
}

impl Provider for HttpProvider {
    fn id(&self) -> &str {
        self.kind.id()
    }
    fn display_name(&self) -> &str {
        match self.kind {
            ProviderKind::OpenAi => "OpenAI",
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::Google => "Google Gemini",
            ProviderKind::DeepSeek => "DeepSeek",
            ProviderKind::Mistral => "Mistral",
            ProviderKind::Qwen => "Qwen",
            ProviderKind::Groq => "Groq",
            ProviderKind::OpenRouter => "OpenRouter",
            ProviderKind::Ollama => "Ollama (local)",
            ProviderKind::Compatible => "OpenAI-compatible",
            ProviderKind::Demo => "Demo (offline)",
        }
    }
    fn is_local(&self) -> bool {
        self.kind == ProviderKind::Ollama
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let (url, body) = build_request(self.kind, &self.base_url, &self.model, request)?;
        // Shared HTTP layer: system TLS roots + env proxy, so real
        // model calls work in proxied environments too.
        let mut req = dream_http::agent_for(&url, self.timeout_secs).post(&url);
        if let Some((k, v)) = self.auth_header() {
            req = req.header(&k, &v);
        }
        if self.kind == ProviderKind::Anthropic {
            req = req.header("anthropic-version", "2023-06-01");
        }
        if self.kind == ProviderKind::OpenRouter {
            req = req.header("HTTP-Referer", "https://github.com/dream-agent/dream-agent");
            req = req.header("X-Title", "Dream Agent");
        }
        let mut resp = req
            .send_json(body)
            .map_err(|e| anyhow!("{} request failed: {}", self.kind.id(), e))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| anyhow!("read response: {}", e))?;
        if !(200..300).contains(&status) {
            return Err(anyhow!(
                "{} returned HTTP {}: {}",
                self.kind.id(),
                status,
                text.chars().take(300).collect::<String>()
            ));
        }
        parse_response(self.kind, &text, &self.model)
    }
}

/// Build (url, json body) for a chat request. Pure — unit-testable
/// without any network.
pub fn build_request(
    kind: ProviderKind,
    base_url: &str,
    model: &str,
    request: &ChatRequest,
) -> Result<(String, serde_json::Value)> {
    let messages: Vec<serde_json::Value> = request
        .messages
        .iter()
        .map(|m| serde_json::json!({"role": m.role, "content": m.content}))
        .collect();
    match kind {
        ProviderKind::Anthropic => {
            let system = request
                .messages
                .iter()
                .find(|m| m.role == "system")
                .map(|m| m.content.clone());
            let msgs: Vec<_> = request
                .messages
                .iter()
                .filter(|m| m.role != "system")
                .map(|m| serde_json::json!({"role": m.role, "content": m.content}))
                .collect();
            let mut body = serde_json::json!({
                "model": model, "max_tokens": 4096, "messages": msgs,
            });
            if let Some(s) = system {
                body["system"] = serde_json::json!(s);
            }
            Ok((
                format!("{}/v1/messages", base_url.trim_end_matches('/')),
                body,
            ))
        }
        ProviderKind::Google => {
            let parts: Vec<serde_json::Value> = request
                .messages
                .iter()
                .map(|m| {
                    serde_json::json!({"role": if m.role == "user" { "user" } else { "model" },
                        "parts": [{"text": m.content}]})
                })
                .collect();
            let url = format!(
                "{}/v1beta/models/{}:generateContent",
                base_url.trim_end_matches('/'),
                model
            );
            Ok((url, serde_json::json!({"contents": parts})))
        }
        ProviderKind::Ollama => Ok((
            format!("{}/api/chat", base_url.trim_end_matches('/')),
            serde_json::json!({"model": model, "messages": messages, "stream": false}),
        )),
        _ => {
            let mut body = serde_json::json!({
                "model": model, "messages": messages, "temperature": request.temperature,
            });
            if request.json_mode {
                body["response_format"] = serde_json::json!({"type": "json_object"});
            }
            Ok((
                format!("{}/chat/completions", base_url.trim_end_matches('/')),
                body,
            ))
        }
    }
}

/// Parse a provider's chat response body. Pure — unit-testable.
pub fn parse_response(kind: ProviderKind, body: &str, model: &str) -> Result<ChatResponse> {
    let v: serde_json::Value = serde_json::from_str(body)?;
    let text = match kind {
        ProviderKind::Anthropic => v["content"][0]["text"].as_str().unwrap_or("").to_string(),
        ProviderKind::Google => v["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        ProviderKind::Ollama => v["message"]["content"].as_str().unwrap_or("").to_string(),
        _ => v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    };
    if text.is_empty() {
        return Err(anyhow!("{} returned an empty reply", kind.id()));
    }
    let (input_tokens, output_tokens) = match kind {
        ProviderKind::Anthropic => (
            v["usage"]["input_tokens"].as_u64().map(|n| n as u32),
            v["usage"]["output_tokens"].as_u64().map(|n| n as u32),
        ),
        ProviderKind::Google => (
            v["usageMetadata"]["promptTokenCount"]
                .as_u64()
                .map(|n| n as u32),
            v["usageMetadata"]["candidatesTokenCount"]
                .as_u64()
                .map(|n| n as u32),
        ),
        _ => (
            v["usage"]["prompt_tokens"].as_u64().map(|n| n as u32),
            v["usage"]["completion_tokens"].as_u64().map(|n| n as u32),
        ),
    };
    Ok(ChatResponse {
        text,
        model: model.to_string(),
        input_tokens,
        output_tokens,
        finish_reason: v["choices"][0]["finish_reason"]
            .as_str()
            .or(v["stop_reason"].as_str())
            .map(|s| s.to_string()),
    })
}

/// Try providers in order until one succeeds. A failure (including
/// HTTP 429 rate-limit) moves to the next provider; the caller records
/// a `ModelFallback` event with the reason.
pub fn chat_with_fallback(
    providers: &[Box<dyn Provider>],
    request: &ChatRequest,
) -> Result<(ChatResponse, String)> {
    let mut last_err: Option<anyhow::Error> = None;
    for p in providers {
        match p.chat(request) {
            Ok(resp) => return Ok((resp, p.id().to_string())),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("no providers configured")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(text: &str) -> ChatRequest {
        ChatRequest {
            messages: vec![ChatMessage::user(text)],
            model: "test".to_string(),
            temperature: 0.5,
            json_mode: false,
        }
    }

    #[test]
    fn google_provider_sends_api_key_header() {
        // Fake key, request construction only — no network call.
        let p = HttpProvider::new(
            ProviderKind::Google,
            "gemini-test".to_string(),
            Some("fake-test-key".to_string()),
        );
        assert_eq!(
            p.auth_header(),
            Some(("x-goog-api-key".to_string(), "fake-test-key".to_string()))
        );
    }

    #[test]
    fn demo_provider_answers_offline() {
        let p = DemoProvider;
        assert!(p.is_local());
        let r = p.chat(&req("hello")).unwrap();
        assert!(r.text.contains("hello"));
        assert_eq!(r.model, "demo-1");
    }

    #[test]
    fn openai_compatible_request_shape() {
        let (url, body) = build_request(
            ProviderKind::OpenAi,
            "https://api.openai.com/v1",
            "gpt-5.1",
            &req("hi"),
        )
        .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(body["model"], "gpt-5.1");
        assert_eq!(body["messages"][0]["content"], "hi");
        assert_eq!(body["temperature"], 0.5);
    }

    #[test]
    fn anthropic_request_moves_system_out_of_messages() {
        let r = ChatRequest {
            messages: vec![ChatMessage::system("be helpful"), ChatMessage::user("hi")],
            model: "claude-opus-4-5".to_string(),
            temperature: 0.7,
            json_mode: false,
        };
        let (url, body) = build_request(
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
            "claude-opus-4-5",
            &r,
        )
        .unwrap();
        assert_eq!(url, "https://api.anthropic.com/v1/messages");
        assert_eq!(body["system"], "be helpful");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["max_tokens"], 4096);
    }

    #[test]
    fn gemini_and_ollama_request_shapes() {
        let (url, _) = build_request(
            ProviderKind::Google,
            "https://generativelanguage.googleapis.com",
            "gemini-3-pro",
            &req("hi"),
        )
        .unwrap();
        assert!(url.contains("gemini-3-pro:generateContent"));
        let (url, body) = build_request(
            ProviderKind::Ollama,
            "http://127.0.0.1:11434",
            "llama3.1",
            &req("hi"),
        )
        .unwrap();
        assert_eq!(url, "http://127.0.0.1:11434/api/chat");
        assert_eq!(body["stream"], false);
    }

    #[test]
    fn response_parsers_extract_text_and_tokens() {
        let openai = r#"{"choices":[{"message":{"content":"hello there"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#;
        let r = parse_response(ProviderKind::OpenAi, openai, "gpt-5.1").unwrap();
        assert_eq!(r.text, "hello there");
        assert_eq!(r.input_tokens, Some(5));
        assert_eq!(r.output_tokens, Some(2));

        let anthropic =
            r#"{"content":[{"text":"hi"}],"usage":{"input_tokens":3,"output_tokens":1}}"#;
        let r = parse_response(ProviderKind::Anthropic, anthropic, "claude-opus-4-5").unwrap();
        assert_eq!(r.text, "hi");
        assert_eq!(r.input_tokens, Some(3));

        let ollama = r#"{"message":{"content":"local hi"}}"#;
        let r = parse_response(ProviderKind::Ollama, ollama, "llama3.1").unwrap();
        assert_eq!(r.text, "local hi");
    }

    #[test]
    fn empty_reply_is_an_error() {
        let body = r#"{"choices":[{"message":{"content":""}}]}"#;
        assert!(parse_response(ProviderKind::OpenAi, body, "gpt-5.1").is_err());
    }

    #[test]
    fn provider_kinds_resolve_and_know_their_keys() {
        assert_eq!(ProviderKind::from_id("openai"), Some(ProviderKind::OpenAi));
        assert_eq!(ProviderKind::from_id("GEMINI"), Some(ProviderKind::Google));
        assert_eq!(ProviderKind::from_id("nope"), None);
        assert_eq!(ProviderKind::OpenAi.api_key_env(), Some("OPENAI_API_KEY"));
        assert_eq!(ProviderKind::Ollama.api_key_env(), None);
        assert_eq!(ProviderKind::Demo.api_key_env(), None);
        assert_eq!(
            ProviderKind::Groq.openai_compatible_base(),
            Some("https://api.groq.com/openai/v1")
        );
        assert_eq!(ProviderKind::Anthropic.openai_compatible_base(), None);
    }

    #[test]
    fn fallback_chain_skips_failures() {
        struct Failing;
        impl Provider for Failing {
            fn id(&self) -> &str {
                "failing"
            }
            fn display_name(&self) -> &str {
                "Failing"
            }
            fn chat(&self, _r: &ChatRequest) -> Result<ChatResponse> {
                Err(anyhow!("rate limited (429)"))
            }
        }
        let providers: Vec<Box<dyn Provider>> = vec![Box::new(Failing), Box::new(DemoProvider)];
        let (resp, used) = chat_with_fallback(&providers, &req("hi")).unwrap();
        assert_eq!(used, "demo");
        assert!(resp.text.contains("hi"));
    }

    #[test]
    fn fallback_chain_errors_when_all_fail() {
        struct Failing;
        impl Provider for Failing {
            fn id(&self) -> &str {
                "failing"
            }
            fn display_name(&self) -> &str {
                "Failing"
            }
            fn chat(&self, _r: &ChatRequest) -> Result<ChatResponse> {
                Err(anyhow!("down"))
            }
        }
        let providers: Vec<Box<dyn Provider>> = vec![Box::new(Failing)];
        assert!(chat_with_fallback(&providers, &req("hi")).is_err());
    }

    #[test]
    fn http_provider_from_env_errors_without_key() {
        std::env::remove_var("OPENAI_API_KEY");
        assert!(HttpProvider::from_env(ProviderKind::OpenAi, None).is_err());
        // Ollama needs no key.
        assert!(HttpProvider::from_env(ProviderKind::Ollama, None).is_ok());
    }
}
