//! ComfyUI HTTP/WebSocket client.
//!
//! All tests use ephemeral mock servers bound to `127.0.0.1:0` so no live
//! ComfyUI installation is ever contacted.

use crate::comfy::types::{
    extract_outputs_from_history_outputs, ObjectInfoMap, OutputMediaRef, PromptSubmitResponse,
    UserDataEntry, WorkflowFileEntry, ComfyWsEvent,
};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone)]
pub struct ComfyClient {
    base_url: String,
    http: reqwest::Client,
}

impl ComfyClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let base = base_url.into();
        let base_url = base.trim_end_matches('/').to_string();
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .expect("failed to build reqwest client");
        Self { base_url, http }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Checks connectivity: `GET /system_stats` with a fallback to
    /// `GET /queue`. Succeeds when either endpoint responds with 2xx.
    pub async fn check_connection(&self) -> Result<()> {
        for path in ["/system_stats", "/queue"] {
            let url = format!("{}{}", self.base_url, path);
            match self.http.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => return Ok(()),
                _ => continue,
            }
        }
        Err(anyhow!(
            "cannot reach ComfyUI at '{}' (/system_stats and /queue both failed)",
            self.base_url
        ))
    }

    /// Lists `.json` workflow entries under ComfyUI's `workflows` directory
    /// recursively, merging `/v2/userdata` (with recursive directory traversal)
    /// and `/userdata` (`dir=workflows/` and `dir=workflows`) so nested folders
    /// and newer ComfyUI wire formats are never missed.
    pub async fn list_workflows(&self) -> Result<Vec<WorkflowFileEntry>> {
        use std::collections::{BTreeMap, HashSet, VecDeque};

        let mut merged: BTreeMap<String, WorkflowFileEntry> = BTreeMap::new();
        let mut any_endpoint_ok = false;

        // 1) Try `/v2/userdata?path=workflows` recursively (handles nested directories).
        let mut dir_queue: VecDeque<String> = VecDeque::new();
        let mut visited_dirs: HashSet<String> = HashSet::new();
        dir_queue.push_back(String::new());
        visited_dirs.insert(String::new());

        while let Some(rel_dir) = dir_queue.pop_front() {
            if visited_dirs.len() > 200 {
                break;
            }
            let api_path = if rel_dir.is_empty() {
                "workflows".to_string()
            } else {
                format!("workflows/{}", rel_dir)
            };
            let url = format!(
                "{}/v2/userdata?path={}",
                self.base_url,
                urlencoding::encode(&api_path)
            );
            let Ok(resp) = self.http.get(&url).send().await else {
                break;
            };
            if !resp.status().is_success() {
                break;
            }
            let Ok(listing) = resp.json::<Value>().await else {
                break;
            };
            any_endpoint_ok = true;
            for entry in crate::comfy::types::parse_userdata_entries(&listing) {
                match entry {
                    UserDataEntry::Directory(d) => {
                        let norm = normalize_workflow_rel_path(&d, &rel_dir);
                        if !norm.is_empty() && visited_dirs.insert(norm.clone()) {
                            dir_queue.push_back(norm);
                        }
                    }
                    UserDataEntry::Path(p) => {
                        let norm = normalize_workflow_rel_path(&p, &rel_dir);
                        if is_json_file(&norm) {
                            merged.entry(norm.clone()).or_insert(WorkflowFileEntry {
                                path: norm,
                                size: None,
                                modified: None,
                            });
                        }
                    }
                    UserDataEntry::Entry(mut e) => {
                        let norm = normalize_workflow_rel_path(&e.path, &rel_dir);
                        if is_json_file(&norm) {
                            e.path = norm.clone();
                            merged.entry(norm).or_insert(e);
                        }
                    }
                }
            }
        }

        // 2) Also query `/userdata` (both `dir=workflows/` and `dir=workflows`,
        //    with `recurse=true`) to support all ComfyUI versions and catch any
        //    entries omitted by `/v2/userdata`.
        let v1_urls = [
            format!(
                "{}/userdata?dir=workflows/&recurse=true&full_info=true",
                self.base_url
            ),
            format!(
                "{}/userdata?dir=workflows&recurse=true&full_info=true",
                self.base_url
            ),
            format!("{}/userdata?dir=workflows/&recurse=true", self.base_url),
            format!("{}/userdata?dir=workflows&recurse=true", self.base_url),
        ];

        for url in &v1_urls {
            let Ok(resp) = self.http.get(url).send().await else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(listing) = resp.json::<Value>().await else {
                continue;
            };
            any_endpoint_ok = true;
            let mut found_in_this = 0usize;
            for entry in crate::comfy::types::parse_userdata_entries(&listing) {
                match entry {
                    UserDataEntry::Path(p) => {
                        let norm = normalize_workflow_rel_path(&p, "");
                        if is_json_file(&norm) {
                            found_in_this += 1;
                            merged.entry(norm.clone()).or_insert(WorkflowFileEntry {
                                path: norm,
                                size: None,
                                modified: None,
                            });
                        }
                    }
                    UserDataEntry::Entry(mut e) => {
                        let norm = normalize_workflow_rel_path(&e.path, "");
                        if is_json_file(&norm) {
                            found_in_this += 1;
                            e.path = norm.clone();
                            merged.entry(norm).or_insert(e);
                        }
                    }
                    UserDataEntry::Directory(_) => {}
                }
            }
            if found_in_this > 0 {
                break;
            }
        }

        if !any_endpoint_ok {
            return Err(anyhow!(
                "failed to fetch workflow list from /v2/userdata and /userdata"
            ));
        }

        Ok(merged.into_values().collect())
    }

    /// Fetches a workflow JSON from `/userdata`, normalizing the path so it
    /// lives under `workflows/` and URL-encoding the full relative path.
    pub async fn get_workflow_json(&self, comfy_path: &str) -> Result<Value> {
        let norm = comfy_path.replace('\\', "/");
        let trimmed = norm.trim_start_matches('/');
        let relative = if trimmed.starts_with("workflows/") {
            trimmed.to_string()
        } else {
            format!("workflows/{}", trimmed)
        };
        let encoded = urlencoding::encode(&relative);
        let url = format!("{}/userdata/{}", self.base_url, encoded);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("failed to fetch workflow '{}'", comfy_path))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!(
                "failed to fetch workflow '{}': HTTP {} ({})",
                comfy_path,
                status,
                resp.text().await.unwrap_or_default()
            ));
        }
        resp.json::<Value>()
            .await
            .with_context(|| format!("failed to parse workflow '{}'", comfy_path))
    }

    pub async fn get_object_info(&self) -> Result<ObjectInfoMap> {
        let resp = self
            .http
            .get(format!("{}/object_info", self.base_url))
            .send()
            .await
            .context("/object_info request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("/object_info returned HTTP {}", status));
        }
        resp.json::<ObjectInfoMap>()
            .await
            .context("/object_info parse failed")
    }

    pub async fn get_view_bytes(
        &self,
        filename: &str,
        subfolder: &str,
        folder_type: &str,
    ) -> Result<Vec<u8>> {
        let resp = self
            .http
            .get(format!("{}/view", self.base_url))
            .query(&[
                ("filename", filename),
                ("subfolder", subfolder),
                ("type", folder_type),
            ])
            .send()
            .await
            .context("/view request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!(
                "/view returned HTTP {} for '{}'",
                status,
                filename
            ));
        }
        resp.bytes().await.context("/view body read failed").map(|b| b.to_vec())
    }

    /// Submits an API-format prompt to ComfyUI, returning the submission id.
    pub async fn queue_prompt(
        &self,
        api_prompt: &Value,
        client_id: &str,
    ) -> Result<PromptSubmitResponse> {
        let resp = self
            .http
            .post(format!("{}/prompt", self.base_url))
            .json(&json!({ "prompt": api_prompt, "client_id": client_id }))
            .send()
            .await
            .context("/prompt request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!(
                "/prompt rejected by ComfyUI (HTTP {}): {}",
                status,
                resp.text().await.unwrap_or_default()
            ));
        }
        resp.json::<PromptSubmitResponse>()
            .await
            .context("/prompt response parse failed")
    }

    pub async fn interrupt(&self) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/interrupt", self.base_url))
            .send()
            .await
            .context("/interrupt request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("/interrupt returned HTTP {}", status));
        }
        Ok(())
    }

    pub async fn free_memory(&self, unload_models: bool, free_memory: bool) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/free", self.base_url))
            .json(&json!({
                "unload_models": unload_models,
                "free_memory": free_memory,
            }))
            .send()
            .await
            .context("/free request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("/free returned HTTP {}", status));
        }
        Ok(())
    }

    /// Fetches `/history/{prompt_id}` and extracts the media refs of the run.
    pub async fn get_history_outputs(&self, prompt_id: &str) -> Result<Vec<OutputMediaRef>> {
        let resp = self
            .http
            .get(format!("{}/history/{}", self.base_url, prompt_id))
            .send()
            .await
            .with_context(|| format!("/history request failed for '{}'", prompt_id))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!(
                "/history returned HTTP {} for '{}'",
                status,
                prompt_id
            ));
        }
        let json: Value = resp
            .json()
            .await
            .with_context(|| format!("/history parse failed for '{}'", prompt_id))?;
        let outputs = json
            .get(prompt_id)
            .and_then(|entry| entry.get("outputs"))
            .cloned()
            .unwrap_or(Value::Null);
        Ok(extract_outputs_from_history_outputs(&outputs))
    }

    /// Returns the API-format prompt object of the most recent queued run
    /// found in `GET /history?max_items=1`, or `None` when the history is
    /// empty or lacks a usable entry.
    pub async fn get_latest_history_api_prompt(&self) -> Result<Option<Value>> {
        let resp = self
            .http
            .get(format!("{}/history?max_items=1", self.base_url))
            .send()
            .await
            .context("/history request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("/history returned HTTP {}", status));
        }
        let json: Value = resp
            .json()
            .await
            .context("/history parse failed")?;
        let mut best: Option<(u64, Value)> = None;
        if let Some(obj) = json.as_object() {
            for (_, entry) in obj {
                let Some(prompt) = entry.get("prompt").and_then(Value::as_array) else {
                    continue;
                };
                let queue_number = prompt.first().and_then(Value::as_u64).unwrap_or(0);
                match entry.get("prompt").and_then(|p| p.get(2)).cloned() {
                    Some(api_prompt)
                        if best.as_ref().map_or(true, |(n, _)| queue_number >= *n) =>
                    {
                        best = Some((queue_number, api_prompt));
                    }
                    _ => {}
                }
            }
        }
        Ok(best.map(|(_, api_prompt)| api_prompt))
    }

    /// Connects to ComfyUI's `/ws` endpoint and forwards parsed events to
    /// `tx` until the cancellation channel signals `true`.
    pub async fn listen_ws(
        &self,
        client_id: &str,
        tx: tokio::sync::mpsc::UnboundedSender<ComfyWsEvent>,
        mut cancel: tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{}", rest)
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{}", rest)
        } else {
            self.base_url.clone()
        };
        let url = format!("{}/ws?clientId={}", ws_base, urlencoding::encode(client_id));
        let (mut ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .with_context(|| format!("WebSocket connect failed: {}", url))?;
        use futures_util::StreamExt;

        loop {
            if *cancel.borrow() {
                break;
            }
            let msg = tokio::select! {
                m = ws.next() => m,
                _ = cancel.changed() => {
                    if *cancel.borrow() {
                        break;
                    }
                    continue;
                }
            };
            match msg {
                Some(Ok(Message::Text(text))) => {
                    if let Some(event) = parse_ws_text_message(&text) {
                        let _ = tx.send(event);
                    }
                }
                Some(Ok(Message::Binary(data))) => {
                    // ComfyUI preview frame: 4-byte event type, then image bytes.
                    if data.len() > 8 && u32::from_be_bytes(data[..4].try_into().unwrap()) == 1 {
                        let _ = tx.send(ComfyWsEvent::BinaryPreview {
                            bytes: data[8..].to_vec(),
                        });
                    }
                }
                Some(Ok(Message::Close(_))) => break,
                Some(Err(e)) => {
                    return Err(anyhow!("WebSocket error: {}", e));
                }
                None => break,
                Some(Ok(_)) => {}
            }
        }
        Ok(())
    }
}

fn is_json_file(path: &str) -> bool {
    path.to_lowercase().ends_with(".json")
}

/// Normalize a path returned by `/userdata` or `/v2/userdata` into a clean
/// forward-slash path relative to `workflows/`.
fn normalize_workflow_rel_path(raw: &str, current_rel_dir: &str) -> String {
    let norm = raw.replace('\\', "/");
    let trimmed = norm.trim_matches('/');
    let without_root = trimmed
        .strip_prefix("workflows/")
        .unwrap_or(trimmed)
        .trim_matches('/');
    if current_rel_dir.is_empty() {
        return without_root.to_string();
    }
    let dir_clean = current_rel_dir.trim_matches('/');
    if without_root == dir_clean || without_root.starts_with(&format!("{}/", dir_clean)) {
        without_root.to_string()
    } else if without_root.is_empty() {
        dir_clean.to_string()
    } else {
        format!("{}/{}", dir_clean, without_root)
    }
}

/// Parses a ComfyUI WebSocket text frame into a [`ComfyWsEvent`].
/// Returns `None` for unrecognized or malformed payloads.
pub fn parse_ws_text_message(text: &str) -> Option<ComfyWsEvent> {
    let val: Value = serde_json::from_str(text).ok()?;
    let msg_type = val.get("type")?.as_str()?;
    let data = val.get("data").cloned().unwrap_or(Value::Null);
    match msg_type {
        "status" => {
            let queue_remaining = data
                .get("status")
                .and_then(|s| s.get("exec_info"))
                .or_else(|| data.get("exec_info"))
                .and_then(|info| info.get("queue_remaining"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            Some(ComfyWsEvent::Status { queue_remaining })
        }
        "execution_start" => Some(ComfyWsEvent::ExecutionStart {
            prompt_id: data.get("prompt_id").and_then(Value::as_str)?.to_string(),
        }),
        "executing" => Some(ComfyWsEvent::Executing {
            prompt_id: data.get("prompt_id").and_then(Value::as_str)?.to_string(),
            node: data
                .get("node")
                .and_then(Value::as_str)
                .map(String::from),
        }),
        "progress" => Some(ComfyWsEvent::Progress {
            prompt_id: data
                .get("prompt_id")
                .and_then(Value::as_str)
                .map(String::from),
            node: data
                .get("node")
                .and_then(Value::as_str)
                .map(String::from),
            value: data.get("value").and_then(Value::as_u64).unwrap_or(0),
            max: data.get("max").and_then(Value::as_u64).unwrap_or(0),
        }),
        "executed" => {
            let prompt_id = data.get("prompt_id").and_then(Value::as_str)?.to_string();
            let node = data.get("node").and_then(Value::as_str)?.to_string();
            let outputs = if let Some(outputs_obj) = data.get("outputs") {
                extract_outputs_from_history_outputs(outputs_obj)
            } else if let Some(single_out) = data.get("output") {
                let mut wrapped = serde_json::Map::new();
                wrapped.insert(node.clone(), single_out.clone());
                extract_outputs_from_history_outputs(&Value::Object(wrapped))
            } else {
                Vec::new()
            };
            Some(ComfyWsEvent::Executed {
                prompt_id,
                node,
                outputs,
            })
        }
        "execution_error" => Some(ComfyWsEvent::ExecutionError {
            prompt_id: data.get("prompt_id").and_then(Value::as_str)?.to_string(),
            node_id: data
                .get("node_id")
                .and_then(Value::as_str)
                .map(String::from),
            node_type: data
                .get("node_type")
                .and_then(Value::as_str)
                .map(String::from),
            exception_message: data
                .get("exception_message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }),
        "execution_interrupted" => Some(ComfyWsEvent::ExecutionInterrupted {
            prompt_id: data
                .get("prompt_id")
                .and_then(Value::as_str)
                .map(String::from),
        }),
        _ => None,
    }
}

// ------------------------------- Tests ------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct MockResponses {
        /// Exact request log lines ("METHOD PATH") observed by the server.
        requests: Arc<Mutex<Vec<String>>>,
    }

    fn respond_line(status: u16, content_type: &'static str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            status,
            content_type,
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    async fn handle_connection(mut stream: tokio::net::TcpStream, mock: MockResponses) {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            // Read until we see the end of headers.
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            if let Some(pos) = find_header_end(&buf) {
                let request = String::from_utf8_lossy(&buf[..pos]).to_string();
                let request_line = request.lines().next().unwrap_or("").to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                mock.requests
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", method, path));

                // Read the full body if Content-Length is declared.
                let content_length = request
                    .lines()
                    .find(|l| {
                        l.to_ascii_lowercase().starts_with("content-length:")
                    })
                    .and_then(|l| l.split(':').nth(1).map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                    .unwrap_or(0);
                // Wait until we have received content_length bytes after headers.
                // Note: `pos` already points immediately after `\r\n\r\n`.
                while buf.len() < pos + content_length {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let body_bytes = buf[pos..pos + content_length].to_vec();
                let body_str = String::from_utf8_lossy(&body_bytes).to_string();

                // Route the request.
                let response = route_request(&method, &path, &body_str);
                if stream.write_all(&response).await.is_err() {
                    return;
                }
                return; // one request per connection (Connection: close)
            }
        }
    }

    fn find_header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
    }

    fn route_request(_method: &str, path: &str, body: &str) -> Vec<u8> {
        match path {
            p if p.starts_with("/userdata?dir=workflows&recurse=true&full_info=true") => respond_line(
                200,
                "application/json",
                br#"[{"path":"b_flow.json","size":12,"modified":1.5},{"path":"Z_final.JSON","size":8,"modified":2.5},{"path":"notes.txt","size":4,"modified":3.5},{"path":"sub/deep.json","size":6,"modified":4.5},{"path":"sub/deep.png","size":100,"modified":5.5}]"#,
            ),
            p if p.starts_with("/userdata?dir=workflows&recurse=true") => respond_line(
                200,
                "application/json",
                br#"["a_flow.json","ignore_me.txt"]"#,
            ),
            p if p.starts_with("/userdata/workflows%2Fsample.json") => respond_line(
                200,
                "application/json",
                br#"{"nodes":[{"id":"1","type":"KSampler"}]}"#,
            ),
            "/object_info" => respond_line(
                200,
                "application/json",
                br#"{"KSampler":{"input_order":{"required":["model","seed"],"optional":["steps"]}}}"#,
            ),
            "/prompt" => {
                assert!(
                    body.contains("\"prompt\"") && body.contains("\"client_id\""),
                    "unexpected /prompt body: {}",
                    body
                );
                respond_line(200, "application/json", br#"{"prompt_id":"test-abc","number":7}"#)
            }
            "/free" => respond_line(200, "application/json", b"{}"),
            "/interrupt" => respond_line(200, "application/json", b"{}"),
            "/queue" => respond_line(200, "application/json", b"{}"),
            p if p.starts_with("/view") => {
                respond_line(200, "image/png", &[0u8, 1, 2, 3, 4, 5])
            }
            p if p.starts_with("/history/") => respond_line(
                200,
                "application/json",
                br#"{"test-abc":{"outputs":{"11":{"images":[{"filename":"out.png","subfolder":"out","type":"output"}],"videos":[{"filename":"clip.mp4","type":"output"}]}}}}"#,
            ),
            "/history" => respond_line(
                200,
                "application/json",
                br#"{"p1":{"prompt":[1,null,null,{"nodes":[]}],"status":{"status_str":"success"}},"p2":{"prompt":[3,null,null,{"nodes":[]}]}}"#,
            ),
            _ => respond_line(404, "text/plain", b"not found"),
        }
    }

    async fn spawn_mock_server(mock: MockResponses) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mock = MockResponses {
                    requests: mock.requests.clone(),
                };
                tokio::spawn(handle_connection(stream, mock));
            }
        });
        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn mock_server_userdata_object_info_prompt_free_and_history() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mock = MockResponses {
            requests: requests.clone(),
        };
        let base_url = spawn_mock_server(mock).await;
        let client = ComfyClient::new(&base_url);

        // --- check_connection ---
        assert!(client.check_connection().await.is_ok());

        // --- list_workflows (full_info path) ---
        let workflows = client.list_workflows().await.expect("list");
        assert!(workflows.iter().any(|w| w.path == "sub/deep.json" && w.size == Some(6)));
        assert!(workflows.iter().any(|w| w.path == "Z_final.JSON")); // case-insensitive ext
        assert!(!workflows.iter().any(|w| w.path == "notes.txt"));
        // sorted ascending by path
        let paths: Vec<&str> = workflows.iter().map(|w| w.path.as_str()).collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        assert_eq!(paths, sorted);

        // --- get_workflow_json ---
        let wf = client
            .get_workflow_json("sample.json")
            .await
            .expect("get workflow");
        assert_eq!(
            wf.get("nodes").and_then(|n| n.as_array()).map(|a| a.len()),
            Some(1)
        );

        // --- get_object_info ---
        let oi = client.get_object_info().await.expect("object info");
        assert!(oi.contains_key("KSampler"));

        // --- queue_prompt ---
        let resp = client
            .queue_prompt(&json!({"1": {"class_type": "KSampler"}}), "cid-42")
            .await
            .expect("queue");
        assert_eq!(resp.prompt_id, "test-abc");
        assert_eq!(resp.number, Some(7));

        // --- free_memory / interrupt ---
        assert!(client.free_memory(true, false).await.is_ok());
        assert!(client.interrupt().await.is_ok());

        // --- get_view_bytes ---
        let bytes = client.get_view_bytes("out.png", "out", "output").await.expect("view");
        assert_eq!(bytes, vec![0u8, 1, 2, 3, 4, 5]);

        // --- get_history_outputs ---
        let outputs = client
            .get_history_outputs("test-abc")
            .await
            .expect("history");
        assert!(outputs.iter().any(|o| o.filename == "out.png" && !o.is_video));
        assert!(outputs.iter().any(|o| o.filename == "clip.mp4" && o.is_video));

        // Verify the mock actually received these requests.
        let seen = requests.lock().unwrap().clone();
        assert!(seen.iter().any(|r| r.contains("/prompt")));
        assert!(seen.iter().any(|r| r.contains("/free")));
        assert!(seen.iter().any(|r| r.contains("/interrupt")));
    }

    #[tokio::test]
    async fn parse_ws_events() {
        // status
        match parse_ws_text_message(
            r#"{"type":"status","data":{"exec_info":{"queue_remaining":4}}}"#,
        ) {
            Some(ComfyWsEvent::Status { queue_remaining }) => assert_eq!(queue_remaining, 4),
            other => panic!("unexpected: {:?}", other),
        }

        // executing
        match parse_ws_text_message(
            r#"{"type":"executing","data":{"prompt_id":"p1","node":null}}"#,
        ) {
            Some(ComfyWsEvent::Executing { prompt_id, node }) => {
                assert_eq!(prompt_id, "p1");
                assert!(node.is_none());
            }
            other => panic!("unexpected: {:?}", other),
        }

        // progress
        match parse_ws_text_message(
            r#"{"type":"progress","data":{"prompt_id":"p1","node":"KSampler","value":3,"max":20}}"#,
        ) {
            Some(ComfyWsEvent::Progress { value, max, .. }) => {
                assert_eq!(value, 3);
                assert_eq!(max, 20);
            }
            other => panic!("unexpected: {:?}", other),
        }

        // executed with images and gifs
        match parse_ws_text_message(r#"{"type":"executed","data":{"prompt_id":"p9","node":"9","outputs":{"9":{"images":[{"filename":"a.png","subfolder":"x","type":"output"}],"gifs":["b.gif"]}}}}"#) {
            Some(ComfyWsEvent::Executed { outputs, .. }) => {
                assert!(outputs.iter().any(|o| o.filename == "a.png" && o.subfolder == "x"));
                assert!(outputs.iter().any(|o| o.filename == "b.gif"));
            }
            other => panic!("unexpected: {:?}", other),
        }

        // executed with standard ComfyUI singular `output` shape
        match parse_ws_text_message(r#"{"type":"executed","data":{"prompt_id":"p10","node":"9","output":{"images":[{"filename":"single.png","subfolder":"","type":"output"}]}}}"#) {
            Some(ComfyWsEvent::Executed { outputs, .. }) => {
                assert!(outputs.iter().any(|o| o.filename == "single.png" && o.node_id == "9"));
            }
            other => panic!("unexpected: {:?}", other),
        }

        // execution_error
        match parse_ws_text_message(
            r#"{"type":"execution_error","data":{"prompt_id":"p1","node_id":"5","node_type":"KSampler","exception_message":"boom"}}"#,
        ) {
            Some(ComfyWsEvent::ExecutionError {
                prompt_id,
                node_id,
                node_type,
                exception_message,
            }) => {
                assert_eq!(prompt_id, "p1");
                assert_eq!(node_id.as_deref(), Some("5"));
                assert_eq!(node_type.as_deref(), Some("KSampler"));
                assert_eq!(exception_message, "boom");
            }
            other => panic!("unexpected: {:?}", other),
        }

        // execution_interrupted
        match parse_ws_text_message(r#"{"type":"execution_interrupted","data":{"prompt_id":"p2"}}"#) {
            Some(ComfyWsEvent::ExecutionInterrupted { prompt_id }) => {
                assert_eq!(prompt_id.as_deref(), Some("p2"));
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[tokio::test]
    async fn mock_server_v2_userdata_recursive_directories() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                        if let Some(pos) = find_header_end(&buf) {
                            let req = String::from_utf8_lossy(&buf[..pos]);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let resp = match path {
                                "/v2/userdata?path=workflows" => respond_line(
                                    200,
                                    "application/json",
                                    br#"[
                                        {"name":"root_a.json","path":"workflows/root_a.json","type":"file","size":10},
                                        {"name":"video","path":"workflows","type":"directory"},
                                        {"name":"image","path":"workflows/image","type":"directory"}
                                    ]"#,
                                ),
                                "/v2/userdata?path=workflows%2Fvideo" => respond_line(
                                    200,
                                    "application/json",
                                    br#"[
                                        {"name":"h3_i2v.json","path":"workflows/video","type":"file","size":20},
                                        {"name":"nested","path":"workflows/video/nested","type":"directory"}
                                    ]"#,
                                ),
                                "/v2/userdata?path=workflows%2Fvideo%2Fnested" => respond_line(
                                    200,
                                    "application/json",
                                    br#"[{"name":"deep_wan.json","path":"workflows/video/nested/deep_wan.json","type":"file","size":30}]"#,
                                ),
                                "/v2/userdata?path=workflows%2Fimage" => respond_line(
                                    200,
                                    "application/json",
                                    br#"[{"name":"h3_img.json","path":"workflows/image/h3_img.json","type":"file","size":40}]"#,
                                ),
                                _ => respond_line(404, "text/plain", b"not found"),
                            };
                            let _ = stream.write_all(&resp).await;
                            return;
                        }
                    }
                });
            }
        });

        let client = ComfyClient::new(format!("http://{}", addr));
        let list = client.list_workflows().await.expect("v2 list_workflows");
        let paths: Vec<&str> = list.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "image/h3_img.json",
                "root_a.json",
                "video/h3_i2v.json",
                "video/nested/deep_wan.json",
            ]
        );
    }
}