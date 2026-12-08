//! Strata / OpenAI-compatible LLM client & unload controller.
//!
//! Provides SSE streaming chat (with `reasoning_content` separation),
//! optional Vision `image_url` attachments, model listing, and
//! engine-specific unload requests (Strata / Ollama / LM Studio /
//! llama-server / custom HTTP / custom command).

use std::str::FromStr;
use std::time::Duration;

use anyhow::{anyhow, Context};
use base64::Engine;
use futures_util::StreamExt;
use reqwest::Method;

use crate::models::{AppSettings, ChatRole, LlmEngineKind};

/// Events emitted by [`LlmClient::stream_chat`].
#[derive(Debug, Clone, PartialEq)]
pub enum LlmStreamEvent {
    ReasoningDelta(String),
    ContentDelta(String),
    Done,
    Error(String),
}

/// An inline image attachment sent as an OpenAI-compatible `image_url`.
#[derive(Debug, Clone)]
pub struct LlmImageAttachment {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Request payload for an LLM chat completion.
#[derive(Debug, Clone)]
pub struct LlmChatRequest {
    pub system_prompt: String,
    pub history: Vec<crate::models::ChatMessage>,
    pub user_message: String,
    pub images: Vec<LlmImageAttachment>,
}

/// Thin wrapper around a [`reqwest::Client`] for LLM interactions.
#[derive(Clone)]
pub struct LlmClient {
    http: reqwest::Client,
}

/// Derives the server origin from a configured LLM base URL:
/// strips trailing `/` characters and a trailing `/v1` suffix.
///
/// Example: `http://127.0.0.1:8081/v1` -> `http://127.0.0.1:8081`.
pub fn derive_origin(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/').to_string();
    // Strip the single trailing "/v1" segment if present, then re-trim any
    // trailing slashes that were previously shielded by "/v1".
    let origin = trimmed
        .strip_suffix("/v1")
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| trimmed.to_string());
    origin
}

/// Builds an OpenAI-compatible chat completion payload.
///
/// NOTE: `max_tokens` is intentionally NOT set — Strata/Qwen4 reasoning
/// models need uncapped thinking + content output.
pub fn build_chat_payload(model: &str, req: &LlmChatRequest) -> serde_json::Value {
    use serde_json::{json, Value};

    let mut messages: Vec<Value> = Vec::new();

    if !req.system_prompt.trim().is_empty() {
        messages.push(json!({ "role": "system", "content": req.system_prompt }));
    }

    for msg in &req.history {
        let role = match msg.role {
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
        };
        messages.push(json!({ "role": role, "content": msg.content }));
    }

    // Current user message (plain text or multimodal with 1+ images).
    if req.images.is_empty() {
        messages.push(json!({ "role": "user", "content": req.user_message }));
    } else {
        let mut parts = Vec::with_capacity(1 + req.images.len());
        parts.push(json!({ "type": "text", "text": req.user_message }));
        for img in &req.images {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
            parts.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{}", img.mime_type, encoded) }
            }));
        }
        messages.push(json!({
            "role": "user",
            "content": parts
        }));
    }

    json!({
        "model": model,
        "stream": true,
        "messages": messages
    })
}

/// Parses one SSE `data:` payload line and returns the extracted events.
///
/// - `[DONE]` -> `Some(vec![LlmStreamEvent::Done])`
/// - OpenAI chunk JSON -> extracts `reasoning_content` (with `reasoning`
///   fallback) and `content` from `choices[0].delta`.
/// - Unparseable input -> `None`.
pub fn parse_sse_data_line(data: &str) -> Option<Vec<LlmStreamEvent>> {
    let data = data.trim();
    if data == "[DONE]" {
        return Some(vec![LlmStreamEvent::Done]);
    }
    let value: serde_json::Value = serde_json::from_str(data).ok()?;
    let mut events = Vec::new();
    if let Some(delta) = value.get("choices").and_then(|c| c.get(0)).and_then(|c| c.get("delta")) {
        let extract_rc = |key: &str| -> Option<String> {
            delta.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
        };
        if let Some(rc) = extract_rc("reasoning_content").or_else(|| extract_rc("reasoning")) {
            if !rc.is_empty() {
                events.push(LlmStreamEvent::ReasoningDelta(rc));
            }
        }
        if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
            if !content.is_empty() {
                events.push(LlmStreamEvent::ContentDelta(content.to_string()));
            }
        }
    }
    Some(events)
}

/// Handles a parsed HTTP request (headers + body) and produces a raw HTTP
/// response. Shared by the unit-test mock servers.
#[cfg(test)]
pub(crate) async fn serve_one(
    listener: &tokio::net::TcpListener,
    router: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let router = std::sync::Arc::new(router);
    loop {
        let (mut stream, _) = listener.accept().await?;
        let router = router.clone();
        tokio::spawn(async move {
            let mut buf: Vec<u8> = Vec::new();
            let mut head_idx: Option<usize> = None;
            let mut content_len: usize = 0;
            loop {
                let mut chunk = [0u8; 4096];
                match stream.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
                if let Some(idx) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    head_idx = Some(idx);
                    let headers = String::from_utf8_lossy(&buf[..idx]).to_string();
                    content_len = headers
                        .lines()
                        .find_map(|l| {
                            let lower = l.to_ascii_lowercase();
                            lower
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= idx + 4 + content_len {
                        break;
                    }
                }
            }
            let Some(idx) = head_idx else { return };
            let headers = String::from_utf8_lossy(&buf[..idx]).to_string();
            let _body = String::from_utf8_lossy(&buf[idx + 4..idx + 4 + content_len]).to_string();
            let path = headers
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let (status, resp_body) = router(&path);
            let response = format!(
                "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status,
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
        });
    }
}

impl LlmClient {
    /// Creates a new client with a 5-second connect timeout.
    ///
    /// No short overall timeout: local LLM servers can take minutes on
    /// cold model loads.
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("failed to build reqwest client");
        Self { http }
    }

    /// Lists available model IDs via `GET {base_url}/models`.
    pub async fn list_models(&self, base_url: &str, api_key: &str) -> anyhow::Result<Vec<String>> {
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let mut req = self.http.get(&url);
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("failed to reach {} (list_models)", url))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("list_models failed with HTTP {}: {}", status, url));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .with_context(|| format!("invalid JSON from {} (list_models)", url))?;
        let mut models = Vec::new();
        if let Some(data) = body.get("data").and_then(|d| d.as_array()) {
            for item in data {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    models.push(id.to_string());
                }
            }
        }
        Ok(models)
    }

    /// Streams an OpenAI-compatible chat completion via SSE, forwarding
    /// reasoning/content deltas to `tx`. Stops promptly when `cancel`
    /// flips to `true`. Guarantees exactly one [`LlmStreamEvent::Done`]
    /// on normal completion.
    pub async fn stream_chat(
        &self,
        settings: &AppSettings,
        req: LlmChatRequest,
        tx: tokio::sync::mpsc::UnboundedSender<LlmStreamEvent>,
        cancel: tokio::sync::watch::Receiver<bool>,
    ) -> anyhow::Result<()> {
        let base = settings.llm_base_url.trim_end_matches('/');
        let model = if settings.llm_model.trim().is_empty() {
            let models = self.list_models(&settings.llm_base_url, &settings.llm_api_key).await?;
            models
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("no models available at {}", settings.llm_base_url))?
        } else {
            settings.llm_model.trim().to_string()
        };

        let payload = build_chat_payload(&model, &req);
        let url = format!("{}/chat/completions", base);
        let mut builder = self.http.post(&url);
        builder = builder.header("Content-Type", "application/json");
        if !settings.llm_api_key.is_empty() {
            builder = builder.bearer_auth(&settings.llm_api_key);
        }
        let resp = builder
            .json(&payload)
            .send()
            .await
            .with_context(|| format!("failed to reach {}", url))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("LLM request failed: HTTP {} — {}", status, text));
        }

        let mut cancel = cancel;
        let mut done_sent = false;
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        // Accumulates multi-line SSE `data:` payloads per spec (lines are
        // joined with "\n" until a blank line terminates the event).
        let mut data_acc: Option<String> = None;

        loop {
            if *cancel.borrow() {
                return Ok(());
            }
            let next_chunk = tokio::select! {
                c = stream.next() => c,
                _ = cancel.changed() => {
                    if *cancel.borrow() {
                        return Ok(());
                    }
                    continue;
                }
            };
            let Some(chunk) = next_chunk else {
                break;
            };
            let chunk = chunk?;
            buf.extend_from_slice(&chunk);

            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = buf.drain(..=pos).collect();
                let mut line = String::from_utf8_lossy(&line_bytes).to_string();
                if line.ends_with('\n') {
                    line.pop();
                }
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.trim().is_empty() {
                    // Blank line: end of SSE event.
                    if let Some(data) = data_acc.take() {
                        if let Some(events) = parse_sse_data_line(&data) {
                            for ev in events {
                                if matches!(ev, LlmStreamEvent::Done) {
                                    done_sent = true;
                                }
                                if tx.send(ev).is_err() {
                                    return Ok(()); // receiver dropped
                                }
                                if *cancel.borrow() {
                                    return Ok(()); // cancelled mid-event
                                }
                            }
                        }
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue; // SSE comment line
                }
                if let Some(rest) = line.strip_prefix("data:") {
                    let rest = rest.strip_prefix(' ').unwrap_or(rest);
                    match data_acc.as_mut() {
                        Some(acc) => {
                            acc.push('\n');
                            acc.push_str(rest);
                        }
                        None => {
                            data_acc = Some(rest.to_string());
                        }
                    }
                }
            }
        }

        if !*cancel.borrow() && !done_sent {
            let _ = tx.send(LlmStreamEvent::Done);
        }
        Ok(())
    }

    /// Frees/unloads the currently loaded LLM using the engine-specific
    /// API described by [`LlmEngineKind`]. Returns a human-readable
    /// confirmation message on success.
    pub async fn unload_model(&self, settings: &AppSettings) -> anyhow::Result<String> {
        let origin = derive_origin(&settings.llm_base_url);
        match settings.llm_engine {
            LlmEngineKind::Strata => {
                let urls = [
                    format!("{}/unload?wait=1", origin),
                    format!("{}/v1/unload?wait=1", origin),
                ];
                for url in urls.iter().map(String::as_str) {
                    let mut req = self.http.post(url);
                    req = req.header("Content-Type", "application/json");
                    if !settings.llm_api_key.is_empty() {
                        req = req.bearer_auth(&settings.llm_api_key);
                    }
                    let resp = req
                        .body("{}")
                        .send()
                        .await
                        .with_context(|| format!("failed to reach {}", url))?;
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(format!("LLM unload requested successfully ({})", url));
                    }
                    if status.as_u16() == 404 {
                        continue; // try fallback
                    }
                    let text = resp.text().await.unwrap_or_default();
                    return Err(anyhow!("unload failed: HTTP {} — {}", status, text));
                }
                Err(anyhow!("unload failed: HTTP 404 for {} and {}", urls[0], urls[1]))
            }
            LlmEngineKind::Ollama => {
                let payload = serde_json::json!({
                    "model": settings.llm_model,
                    "keep_alive": 0
                });
                self.post_json(format!("{}/api/generate", origin), payload, settings)
                    .await
                    .map(|s| format!("Ollama unload requested ({})", s))
            }
            LlmEngineKind::LmStudio => {
                let payload = if settings.llm_model.is_empty() {
                    serde_json::json!({})
                } else {
                    serde_json::json!({ "instance_id": settings.llm_model })
                };
                self.post_json(format!("{}/api/v1/models/unload", origin), payload, settings)
                    .await
                    .map(|s| format!("LM Studio unload requested ({})", s))
            }
            LlmEngineKind::LlamaServer => {
                let payload = serde_json::json!({ "model": settings.llm_model });
                self.post_json(format!("{}/models/unload", origin), payload, settings)
                    .await
                    .map(|s| format!("llama-server unload requested ({})", s))
            }
            LlmEngineKind::CustomHttp => {
                let method = Method::from_str(settings.custom_unload_method.as_str())
                    .with_context(|| format!("invalid unload method: {}", settings.custom_unload_method))?;
                let mut req = self.http.request(method.clone(), &settings.custom_unload_url);
                if !settings.custom_unload_body.is_empty() {
                    req = req
                        .header("Content-Type", "application/json")
                        .body(settings.custom_unload_body.clone());
                }
                let resp = req
                    .send()
                    .await
                    .with_context(|| format!("failed to reach {}", settings.custom_unload_url))?;
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    Ok(format!("Custom unload requested successfully ({} {})", method, settings.custom_unload_url))
                } else {
                    Err(anyhow!("custom unload failed: HTTP {} — {}", status, text))
                }
            }
            LlmEngineKind::CustomCommand => {
                let command = settings.custom_unload_command.clone();
                if command.trim().is_empty() {
                    return Err(anyhow!("custom unload command is not configured"));
                }
                tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                    let mut cmd = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
                    let shell_arg = if cfg!(windows) { "/C" } else { "-c" };
                    let output = cmd.arg(shell_arg).arg(&command).output()?;
                    if !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        return Err(anyhow!(
                            "custom unload command failed: {}\nstdout: {}\nstderr: {}",
                            output.status,
                            stdout.trim(),
                            stderr.trim()
                        ));
                    }
                    Ok(format!("Custom unload command finished: {}", command))
                })
                .await?
            }
        }
    }

    /// Sends a JSON POST to `url` and returns the response body if the
    /// request succeeded; otherwise returns an error containing status/body.
    async fn post_json(
        &self,
        url: String,
        payload: serde_json::Value,
        settings: &AppSettings,
    ) -> anyhow::Result<String> {
        let mut req = self.http.post(&url);
        req = req.header("Content-Type", "application/json");
        if !settings.llm_api_key.is_empty() {
            req = req.bearer_auth(&settings.llm_api_key);
        }
        let resp = req
            .json(&payload)
            .send()
            .await
            .with_context(|| format!("failed to reach {}", url))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            Ok(text)
        } else {
            Err(anyhow!("unload request to {} failed: HTTP {} — {}", url, status, text))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ChatMessage, ChatRole, SeedMode};

    fn make_chat_message(role: ChatRole, content: &str) -> ChatMessage {
        ChatMessage {
            id: 0,
            workflow_id: 0,
            role,
            content: content.to_string(),
            reasoning_content: String::new(),
            included_image: false,
            created_at: String::new(),
        }
    }

    #[test]
    fn derive_origin_strips_v1_suffix() {
        assert_eq!(derive_origin("http://127.0.0.1:8081/v1"), "http://127.0.0.1:8081");
        assert_eq!(derive_origin("http://127.0.0.1:8081/v1/"), "http://127.0.0.1:8081");
        assert_eq!(derive_origin("http://127.0.0.1:8081"), "http://127.0.0.1:8081");
        assert_eq!(derive_origin("http://127.0.0.1:8081///v1//"), "http://127.0.0.1:8081");
        // Must not strip "v1" from other segments
        assert_eq!(derive_origin("http://127.0.0.1:8081/v1/v1"), "http://127.0.0.1:8081/v1");
    }

    #[test]
    fn build_chat_payload_text_only_and_vision_base64() {
        let history = vec![
            make_chat_message(ChatRole::User, "hello"),
            make_chat_message(ChatRole::Assistant, "hi there"),
        ];

        // Text-only request
        let req = LlmChatRequest {
            system_prompt: "You are helpful.".to_string(),
            history: history.clone(),
            user_message: "describe a cat".to_string(),
            images: Vec::new(),
        };
        let payload = build_chat_payload("test-model", &req);
        assert_eq!(payload["model"], serde_json::json!("test-model"));
        assert_eq!(payload["stream"], serde_json::json!(true));
        assert!(payload.get("max_tokens").is_none());
        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], serde_json::json!("system"));
        assert_eq!(messages[0]["content"], serde_json::json!("You are helpful."));
        assert_eq!(messages[1]["role"], serde_json::json!("user"));
        assert_eq!(messages[2]["role"], serde_json::json!("assistant"));
        assert!(messages.last().unwrap()["content"].is_string());

        // Vision request with multiple images: image_url parts present, max_tokens still absent
        let bytes = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let bytes2 = vec![0x01, 0x02, 0x03];
        let req = LlmChatRequest {
            system_prompt: String::new(),
            history: history.clone(),
            user_message: "describe these images".to_string(),
            images: vec![
                LlmImageAttachment {
                    mime_type: "image/png".to_string(),
                    bytes: bytes.clone(),
                },
                LlmImageAttachment {
                    mime_type: "image/jpeg".to_string(),
                    bytes: bytes2.clone(),
                },
            ],
        };
        let payload = build_chat_payload("test-model", &req);
        assert!(payload.get("max_tokens").is_none());
        let messages = payload["messages"].as_array().unwrap();
        assert!(messages.iter().all(|m| m["role"] != serde_json::json!("system")));
        let last = messages.last().unwrap();
        assert_eq!(last["role"], serde_json::json!("user"));
        let content = last["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], serde_json::json!("text"));
        assert_eq!(content[0]["text"], serde_json::json!("describe these images"));
        assert_eq!(content[1]["type"], serde_json::json!("image_url"));
        assert_eq!(content[2]["type"], serde_json::json!("image_url"));
        let url = content[1]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(url.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        assert_eq!(decoded, bytes);
    }

    #[test]
    fn parse_sse_separates_reasoning_and_content() {
        let line = r#"{"choices":[{"delta":{"reasoning_content":"let me think","content":"Here is a prompt"}}]}"#;
        let events = parse_sse_data_line(line).unwrap();
        assert_eq!(
            events,
            vec![
                LlmStreamEvent::ReasoningDelta("let me think".to_string()),
                LlmStreamEvent::ContentDelta("Here is a prompt".to_string()),
            ]
        );

        // reasoning fallback key
        let line2 = r#"{"choices":[{"delta":{"reasoning":"short thought"}}]}"#;
        let events2 = parse_sse_data_line(line2).unwrap();
        assert_eq!(
            events2,
            vec![LlmStreamEvent::ReasoningDelta("short thought".to_string())]
        );

        // [DONE]
        assert_eq!(parse_sse_data_line("[DONE]"), Some(vec![LlmStreamEvent::Done]));
        // Garbage -> None
        assert!(parse_sse_data_line("{not json").is_none());
    }

    fn test_settings(base_url: &str) -> AppSettings {
        let mut s = AppSettings::default();
        s.llm_base_url = base_url.to_string();
        s.llm_api_key = String::new();
        s
    }

    #[tokio::test]
    async fn mock_server_strata_unload_and_v1_fallback() {
        // Server whose /unload returns 404 (forces fallback to /v1/unload).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            serve_one(&listener, |path: &str| -> (u16, String) {
                if path.starts_with("/unload") {
                    (404, "{}".to_string())
                } else {
                    (200, "{\"ok\":true}".to_string())
                }
            })
            .await
            .unwrap();
        });

        let settings = test_settings(&base);
        let client = LlmClient::new();
        let result = tokio::time::timeout(Duration::from_secs(5), client.unload_model(&settings))
            .await
            .expect("unload_model timed out");
        assert!(result.is_ok());

        // Primary-path success: /unload returns 200 directly.
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base2 = format!("http://{}", listener2.local_addr().unwrap());
        tokio::spawn(async move {
            serve_one(&listener2, |_path: &str| -> (u16, String) {
                (200, "{\"ok\":true}".to_string())
            })
            .await
            .unwrap();
        });
        let settings2 = test_settings(&base2);
        let result2 = tokio::time::timeout(Duration::from_secs(5), client.unload_model(&settings2))
            .await
            .expect("unload_model timed out");
        assert!(result2.is_ok());
    }

    #[tokio::test]
    async fn mock_server_stream_chat_and_list_models() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            serve_one(&listener, |path: &str| -> (u16, String) {
                if path.starts_with("/models") {
                    (
                        200,
                        r#"{"data":[{"id":"model-a"},{"id":"model-b"}]}"#.to_string(),
                    )
                } else if path.contains("/chat/completions") {
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking...\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"hello world\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (200, sse.to_string())
                } else {
                    (200, "{}".to_string())
                }
            })
            .await
            .unwrap();
        });

        let mut settings = test_settings(&base);
        settings.llm_model = "model-a".to_string();

        let client = LlmClient::new();
        let models = tokio::time::timeout(Duration::from_secs(5), client.list_models(&base, ""))
            .await
            .expect("list_models timed out");
        assert_eq!(models.unwrap(), vec!["model-a".to_string(), "model-b".to_string()]);

        // Auto-detect path: empty llm_model -> uses first model from /models
        settings.llm_model = String::new();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<LlmStreamEvent>();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let req = LlmChatRequest {
            system_prompt: String::new(),
            history: Vec::new(),
            user_message: "give me a prompt".to_string(),
            images: Vec::new(),
        };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            client.stream_chat(&settings, req, tx, cancel_rx),
        )
        .await;
        assert!(result.is_ok(), "stream_chat timed out");
        assert!(result.unwrap().is_ok(), "stream_chat returned error");

        let mut got_reasoning = false;
        let mut got_content = false;
        let mut got_done = false;
        while let Some(ev) = rx.recv().await {
            match ev {
                LlmStreamEvent::ReasoningDelta(s) => {
                    assert_eq!(s, "thinking...");
                    got_reasoning = true;
                }
                LlmStreamEvent::ContentDelta(s) => {
                    assert_eq!(s, "hello world");
                    got_content = true;
                }
                LlmStreamEvent::Done => {
                    got_done = true;
                    break;
                }
                LlmStreamEvent::Error(_) => panic!("unexpected error event"),
            }
        }
        assert!(got_reasoning);
        assert!(got_content);
        assert!(got_done);
        let _ = SeedMode::default();
        let _ = cancel_tx;
    }
}