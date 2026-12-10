use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use eframe::egui;
use tokio::sync::{mpsc, watch};

use crate::comfy::client::ComfyClient;
use crate::comfy::converter::{
    apply_image_overrides_to_api_prompt, apply_overrides_to_api_prompt, bypass_nodes_in_api_prompt,
    convert_ui_to_api, inspect_workflow, ImageOverride,
};
use crate::comfy::types::{
    ComfyWsEvent, NodeConnectionRef, ObjectInfoMap, OutputMediaRef, WorkflowFileEntry,
    WorkflowInspection,
};
use crate::db::{default_db_path, AppDb};
use crate::llm::client::{LlmChatRequest, LlmClient, LlmImageAttachment, LlmStreamEvent};
use crate::llm::parser::ExtractedPrompts;
use crate::media::{decode_media_bytes, guess_image_mime, DecodedMedia, SingleMediaPlayer};
use crate::models::{
    AppSettings, ChatMessage, ChatRole, PromptSlotRole, SavedPrompt, TargetPromptNode,
    WorkflowRecord,
};
use crate::ui;

pub fn prompt_slot_key(node_id: &str, field_name: &str) -> String {
    format!("{}:{}", node_id, field_name)
}

/// Bounded BFS search for a filename (case-insensitive) inside a local directory.
fn find_file_in_dir_bounded(
    root: &Path,
    target_filename: &str,
    max_depth: usize,
    max_entries: usize,
) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    let target_lower = target_filename.to_lowercase();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), 0usize));
    let mut visited = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            visited += 1;
            if visited > max_entries {
                return None;
            }
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.to_lowercase() == target_lower {
                        return Some(path);
                    }
                }
            } else if path.is_dir() && depth < max_depth {
                queue.push_back((path, depth + 1));
            }
        }
    }
    None
}

/// Preview state for one image-input node in the currently loaded workflow.
pub struct RefImageSlot {
    pub node_id: String,
    pub title: String,
    pub class_type: String,
    pub field_name: String,
    pub filename: String,
    pub folder_type: String,
    pub available_files: Vec<String>,
    pub file_filter: String,
    pub downstream_connections: Vec<NodeConnectionRef>,
    pub selected_from_comfy_list: bool,
    pub source_desc: String,
    pub player: SingleMediaPlayer,
    pub raw: Option<(String, Vec<u8>)>,
    pub loading: bool,
    pub error: Option<String>,
    pub include_in_llm: bool,
    /// When true, bypass this image node on ComfyUI execution (and skip Vision LLM attachment).
    pub bypassed: bool,
}

impl RefImageSlot {
    pub fn new(
        node_id: String,
        title: String,
        class_type: String,
        field_name: String,
        filename: String,
        folder_type: String,
        available_files: Vec<String>,
        downstream_connections: Vec<NodeConnectionRef>,
    ) -> Self {
        let tex_name = format!("ref_image_node_{}", node_id);
        Self {
            node_id,
            title,
            class_type,
            field_name,
            filename,
            folder_type,
            available_files,
            file_filter: String::new(),
            downstream_connections,
            selected_from_comfy_list: false,
            source_desc: String::new(),
            player: SingleMediaPlayer::new(tex_name),
            raw: None,
            loading: false,
            error: None,
            include_in_llm: true,
            bypassed: false,
        }
    }
}

/// Asynchronous events returned from background tokio tasks to the egui UI thread.
pub enum AppEvent {
    ComfyRefreshed {
        connected: bool,
        workflows: Vec<WorkflowFileEntry>,
        object_info: Option<ObjectInfoMap>,
        error: Option<String>,
    },
    WorkflowLoaded {
        comfy_path: String,
        raw_json: serde_json::Value,
    },
    WorkflowLoadError {
        comfy_path: String,
        error: String,
    },
    ReferenceImageLoaded {
        node_id: String,
        filename: String,
        resolved_folder_type: Option<String>,
        source_desc: String,
        mime: String,
        raw_bytes: Vec<u8>,
        media: DecodedMedia,
    },
    ReferenceImageError {
        node_id: String,
        filename: String,
        error: String,
    },
    LlmModelsLoaded(Result<Vec<String>, String>),
    LlmStream(LlmStreamEvent),
    LlmUnloadFinished(Result<String, String>),
    ComfyFreeFinished(Result<(), String>),
    ComfyPromptQueued {
        prompt_id: String,
        unload_note: Option<String>,
    },
    ComfyPromptSubmitError(String),
    ComfyInterruptFinished(Result<(), String>),
    ComfyWs(ComfyWsEvent),
    ComfyWsDisconnected(String),
    OutputMediaDecoded {
        media: DecodedMedia,
        filename: String,
    },
    OutputMediaError(String),
    FallbackApiImported(Result<serde_json::Value, String>),
}

pub struct ComfyPromptStudioApp {
    pub db: AppDb,
    pub db_path: PathBuf,
    pub rt: tokio::runtime::Runtime,
    pub settings: AppSettings,
    pub tx: mpsc::UnboundedSender<AppEvent>,
    pub rx: mpsc::UnboundedReceiver<AppEvent>,

    // ComfyUI connection & workflow state
    pub comfy_connected: bool,
    pub comfy_busy: bool,
    pub available_workflows: Vec<WorkflowFileEntry>,
    pub favorite_workflows: HashSet<String>,
    pub workflow_favorites_only: bool,
    pub object_info: ObjectInfoMap,
    pub selected_workflow_path: Option<String>,
    pub current_workflow: Option<WorkflowRecord>,
    pub current_raw_workflow: Option<serde_json::Value>,
    pub current_inspection: Option<WorkflowInspection>,
    pub current_prompt_values: BTreeMap<String, String>,

    // Multiple reference image nodes (LoadImage / LoadImageFromPath / etc.)
    pub ref_image_slots: Vec<RefImageSlot>,
    pub zoomed_ref_node_id: Option<String>,
    pub pinned_graph_node_id: Option<String>,
    pub preview_cache_files: usize,
    pub preview_cache_bytes: u64,

    // Saved prompts (SQLite) state
    pub saved_prompts: Vec<SavedPrompt>,
    pub prompt_search_query: String,
    pub prompt_favorites_only: bool,
    pub save_dialog_open: bool,
    pub save_title: String,
    pub save_memo_ja: String,
    pub save_tags_csv: String,

    // LLM Chat state (Center pane)
    pub available_llm_models: Vec<String>,
    pub chat_messages: Vec<ChatMessage>,
    pub chat_input: String,
    pub streaming_active: bool,
    pub streaming_content: String,
    pub streaming_reasoning: String,
    pub llm_cancel_tx: Option<watch::Sender<bool>>,
    pub system_prompt_expanded: bool,

    // Execution queue & single result preview state (Right pane)
    pub client_id: String,
    pub ws_cancel_tx: Option<watch::Sender<bool>>,
    pub ws_connected: bool,
    pub pending_prompt_ids: VecDeque<String>,
    pub running_prompt_id: Option<String>,
    pub pending_outputs_by_prompt: HashMap<String, Vec<OutputMediaRef>>,
    pub comfy_queue_remaining: usize,
    pub submitting_count: usize,
    pub execution_node: Option<String>,
    pub execution_progress: Option<(u64, u64)>,
    pub execution_status: String,
    pub result_player: SingleMediaPlayer,
    pub last_output_filename: Option<String>,

    // Settings / About modals, IME guard & status banner
    pub settings_open: bool,
    pub about_open: bool,
    pub about_icon_texture: Option<egui::TextureHandle>,
    pub settings_draft: AppSettings,
    pub ime_guard: ui::ime::ImeInputGuard,
    pub status_banner: Option<(String, bool)>,
    pub initial_refresh_done: bool,
}

impl ComfyPromptStudioApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let db_path = default_db_path();
        let db = AppDb::open(&db_path).unwrap_or_else(|e| {
            tracing::error!(
                "Failed to open DB at {:?}: {}; falling back to in-memory DB",
                db_path,
                e
            );
            AppDb::open_in_memory().expect("in-memory sqlite db")
        });
        let settings = db.load_settings().unwrap_or_default();
        let favorite_workflows = db.list_favorite_workflow_paths().unwrap_or_default();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (tx, rx) = mpsc::unbounded_channel();

        Self {
            db,
            db_path,
            rt,
            settings_draft: settings.clone(),
            settings,
            tx,
            rx,
            comfy_connected: false,
            comfy_busy: false,
            available_workflows: Vec::new(),
            favorite_workflows,
            workflow_favorites_only: false,
            object_info: ObjectInfoMap::new(),
            selected_workflow_path: None,
            current_workflow: None,
            current_raw_workflow: None,
            current_inspection: None,
            current_prompt_values: BTreeMap::new(),
            ref_image_slots: Vec::new(),
            zoomed_ref_node_id: None,
            pinned_graph_node_id: None,
            preview_cache_files: 0,
            preview_cache_bytes: 0,
            saved_prompts: Vec::new(),
            prompt_search_query: String::new(),
            prompt_favorites_only: false,
            save_dialog_open: false,
            save_title: String::new(),
            save_memo_ja: String::new(),
            save_tags_csv: String::new(),
            available_llm_models: Vec::new(),
            chat_messages: Vec::new(),
            chat_input: String::new(),
            streaming_active: false,
            streaming_content: String::new(),
            streaming_reasoning: String::new(),
            llm_cancel_tx: None,
            system_prompt_expanded: false,
            client_id: uuid::Uuid::new_v4().to_string(),
            ws_cancel_tx: None,
            ws_connected: false,
            pending_prompt_ids: VecDeque::new(),
            running_prompt_id: None,
            pending_outputs_by_prompt: HashMap::new(),
            comfy_queue_remaining: 0,
            submitting_count: 0,
            execution_node: None,
            execution_progress: None,
            execution_status: "待機中".to_string(),
            result_player: SingleMediaPlayer::new("result_media_preview"),
            last_output_filename: None,
            settings_open: false,
            about_open: false,
            about_icon_texture: None,
            ime_guard: ui::ime::ImeInputGuard::new(),
            status_banner: None,
            initial_refresh_done: false,
        }
    }

    pub fn preview_cache_dir() -> PathBuf {
        ProjectDirs::from("com", "biscui", "BISCUI")
            .map(|d| d.cache_dir().join("preview"))
            .unwrap_or_else(|| std::env::temp_dir().join("biscui_preview"))
    }

    pub fn refresh_preview_cache_stats(&mut self) {
        let dir = Self::preview_cache_dir();
        let mut count = 0usize;
        let mut bytes = 0u64;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    count += 1;
                    if let Ok(meta) = entry.metadata() {
                        bytes += meta.len();
                    }
                }
            }
        }
        self.preview_cache_files = count;
        self.preview_cache_bytes = bytes;
    }

    pub fn clear_preview_cache(&mut self) {
        let dir = Self::preview_cache_dir();
        let mut removed = 0usize;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && std::fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        self.result_player.clear();
        self.last_output_filename = None;
        self.refresh_preview_cache_stats();
        self.set_info(format!("プレビューキャッシュを {} 件削除しました。", removed));
    }

    pub fn remove_target_prompt_node(&mut self, node_id: &str, field_name: &str) {
        let mut removed = false;
        if let Some(ref mut wf) = self.current_workflow {
            let before = wf.target_prompt_nodes.len();
            wf.target_prompt_nodes
                .retain(|t| !(t.node_id == node_id && t.field_name == field_name));
            removed = wf.target_prompt_nodes.len() != before;
        }
        if removed {
            let key = prompt_slot_key(node_id, field_name);
            self.current_prompt_values.remove(&key);
            self.persist_current_workflow();
            self.set_info(format!("プロンプト欄 (Node {}.{}) を外しました。", node_id, field_name));
        }
    }

    pub fn select_ref_image_from_list(
        &mut self,
        node_id: String,
        filename: String,
        folder_type: String,
        ctx: &egui::Context,
    ) {
        if let Some(slot) = self.ref_image_slots.iter_mut().find(|s| s.node_id == node_id) {
            slot.selected_from_comfy_list = true;
        }
        self.load_reference_image_slot(node_id, filename, folder_type, ctx);
    }

    pub fn set_info(&mut self, msg: impl Into<String>) {
        self.status_banner = Some((msg.into(), false));
    }

    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.status_banner = Some((msg.into(), true));
    }

    pub fn persist_current_workflow(&mut self) {
        if let Some(ref wf) = self.current_workflow {
            if let Err(e) = self.db.update_workflow(wf) {
                self.set_error(format!("ワークフロー設定の保存に失敗: {}", e));
            }
        }
    }

    pub fn toggle_workflow_favorite(&mut self, comfy_path: &str) {
        match self.db.toggle_workflow_favorite(comfy_path) {
            Ok(is_fav) => {
                if is_fav {
                    self.favorite_workflows.insert(comfy_path.to_string());
                    self.set_info(format!("★ お気に入りに登録しました: {}", comfy_path));
                } else {
                    self.favorite_workflows.remove(comfy_path);
                    self.set_info(format!("☆ お気に入りを解除しました: {}", comfy_path));
                }
                if let Some(ref mut wf) = self.current_workflow {
                    if wf.comfy_path == comfy_path {
                        wf.is_favorite = is_fav;
                    }
                }
            }
            Err(e) => self.set_error(format!("お気に入り切替に失敗: {}", e)),
        }
    }

    pub fn reload_saved_prompts(&mut self) {
        if let Some(ref wf) = self.current_workflow {
            match self.db.list_saved_prompts(
                wf.id,
                &self.prompt_search_query,
                self.prompt_favorites_only,
            ) {
                Ok(list) => self.saved_prompts = list,
                Err(e) => self.set_error(format!("保存プロンプトの読込に失敗: {}", e)),
            }
        } else {
            self.saved_prompts.clear();
        }
    }

    pub fn reload_chat_messages(&mut self) {
        if let Some(ref wf) = self.current_workflow {
            match self.db.list_chat_messages(wf.id) {
                Ok(msgs) => self.chat_messages = msgs,
                Err(e) => self.set_error(format!("チャット履歴の読込に失敗: {}", e)),
            }
        } else {
            self.chat_messages.clear();
        }
    }

    pub fn selected_vision_images(&self) -> Vec<(String, LlmImageAttachment)> {
        self.ref_image_slots
            .iter()
            .filter(|s| !s.bypassed && s.include_in_llm)
            .filter_map(|s| {
                s.raw.as_ref().map(|(mime, bytes)| {
                    (
                        s.filename.clone(),
                        LlmImageAttachment {
                            mime_type: mime.clone(),
                            bytes: bytes.clone(),
                        },
                    )
                })
            })
            .collect()
    }

    // ---------------------------------------------------------------- Actions

    pub fn refresh_comfy(&mut self, ctx: &egui::Context) {
        self.comfy_busy = true;
        if let Ok(favs) = self.db.list_favorite_workflow_paths() {
            self.favorite_workflows = favs;
        }
        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        self.rt.spawn(async move {
            match client.check_connection().await {
                Ok(()) => {
                    let workflows = client.list_workflows().await.unwrap_or_default();
                    let object_info = client.get_object_info().await.ok();
                    let _ = tx.send(AppEvent::ComfyRefreshed {
                        connected: true,
                        workflows,
                        object_info,
                        error: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::ComfyRefreshed {
                        connected: false,
                        workflows: Vec::new(),
                        object_info: None,
                        error: Some(e.to_string()),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    pub fn ensure_ws_connected(&mut self, ctx: &egui::Context) {
        if self.ws_connected {
            return;
        }
        if let Some(cancel) = self.ws_cancel_tx.take() {
            let _ = cancel.send(true);
        }
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.ws_cancel_tx = Some(cancel_tx);
        self.ws_connected = true;

        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let client_id = self.client_id.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        self.rt.spawn(async move {
            let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
            let fwd_tx = tx.clone();
            let fwd_ctx = ctx.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = ws_rx.recv().await {
                    let _ = fwd_tx.send(AppEvent::ComfyWs(ev));
                    fwd_ctx.request_repaint();
                }
            });
            let res = client.listen_ws(&client_id, ws_tx, cancel_rx).await;
            let _ = forwarder.await;
            let msg = match res {
                Ok(()) => "WebSocket disconnected".to_string(),
                Err(e) => e.to_string(),
            };
            let _ = tx.send(AppEvent::ComfyWsDisconnected(msg));
            ctx.request_repaint();
        });
    }

    pub fn select_workflow(&mut self, comfy_path: String, ctx: &egui::Context) {
        self.selected_workflow_path = Some(comfy_path.clone());
        match self.db.get_or_create_workflow(&comfy_path) {
            Ok(record) => {
                self.current_workflow = Some(record);
                self.reload_saved_prompts();
                self.reload_chat_messages();
            }
            Err(e) => {
                self.set_error(format!("ワークフローDB初期化エラー: {}", e));
                return;
            }
        }

        self.current_raw_workflow = None;
        self.current_inspection = None;
        self.current_prompt_values.clear();
        self.ref_image_slots.clear();
        self.zoomed_ref_node_id = None;

        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.set_info(format!("ワークフロー読込中: {}", comfy_path));

        self.rt.spawn(async move {
            match client.get_workflow_json(&comfy_path).await {
                Ok(raw_json) => {
                    let _ = tx.send(AppEvent::WorkflowLoaded {
                        comfy_path,
                        raw_json,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::WorkflowLoadError {
                        comfy_path,
                        error: e.to_string(),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    /// Load a reference image for a specific image-input node.
    /// Resolution order:
    /// 1. Direct local filesystem read when `filename` is an existing absolute/relative path.
    /// 2. Direct local read under configured `comfy_input_dir_hint` (if set).
    /// 3. ComfyUI HTTP `GET /view?filename=...&subfolder=...&type={folder_type}`.
    pub fn load_reference_image_slot(
        &mut self,
        node_id: String,
        filename: String,
        folder_type: String,
        ctx: &egui::Context,
    ) {
        let trimmed = filename.trim().trim_matches('"').to_string();
        if let Some(slot) = self.ref_image_slots.iter_mut().find(|s| s.node_id == node_id) {
            slot.filename = trimmed.clone();
            slot.folder_type = folder_type.clone();
            slot.error = None;
            if trimmed.is_empty() {
                slot.loading = false;
                slot.player.clear();
                slot.raw = None;
                return;
            }
            slot.loading = true;
        }

        let comfy_url = self.settings.comfy_base_url.clone();
        let input_dir_hint = self.settings.comfy_input_dir_hint.trim().to_string();
        let output_dir_hint = self.settings.comfy_output_dir_hint.trim().to_string();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        self.rt.spawn(async move {
            let fetch_result: Result<(Vec<u8>, String, Option<PathBuf>, Option<String>), String> = async {
                // 1) Direct local file path (e.g. `C:\images\ref.png`)
                let direct_path = PathBuf::from(&trimmed);
                if direct_path.is_file() {
                    let p = direct_path.clone();
                    let bytes = tokio::task::spawn_blocking(move || std::fs::read(&p))
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| format!("ローカルファイル読込失敗 ({}): {}", trimmed, e))?;
                    return Ok((bytes, "ローカル直接参照".to_string(), Some(direct_path), None));
                }

                // Strip optional leading folder prefix like `input/...`, `output/...`, `temp/...`
                let norm_raw = trimmed.replace('\\', "/");
                let norm_trim = norm_raw.trim_start_matches("./").trim_start_matches('/');
                let (detected_type, rel_norm) = if let Some(rest) = norm_trim.strip_prefix("input/") {
                    (Some("input".to_string()), rest.to_string())
                } else if let Some(rest) = norm_trim.strip_prefix("output/") {
                    (Some("output".to_string()), rest.to_string())
                } else if let Some(rest) = norm_trim.strip_prefix("temp/") {
                    (Some("temp".to_string()), rest.to_string())
                } else {
                    (None, norm_trim.to_string())
                };

                // 2) Direct local lookup under configured ComfyUI input/output hints
                for (ftype_name, label, hint_dir) in [
                    ("input", "ComfyUI input フォルダ直接参照", &input_dir_hint),
                    ("output", "ComfyUI output フォルダ直接参照", &output_dir_hint),
                ] {
                    if hint_dir.is_empty() {
                        continue;
                    }
                    for rel in [&rel_norm, &trimmed] {
                        let candidate = Path::new(hint_dir).join(rel);
                        if candidate.is_file() {
                            let p = candidate.clone();
                            let bytes = tokio::task::spawn_blocking(move || std::fs::read(&p))
                                .await
                                .map_err(|e| e.to_string())?
                                .map_err(|e| format!("ローカルフォルダ読込失敗: {}", e))?;
                            return Ok((
                                bytes,
                                label.to_string(),
                                Some(candidate),
                                Some(ftype_name.to_string()),
                            ));
                        }
                    }
                }

                // 3) ComfyUI HTTP `/view`: try primary folder type, then fall back across input/output/temp
                let (subfolder, base_name) = match rel_norm.rsplit_once('/') {
                    Some((sub, name)) => (sub.to_string(), name.to_string()),
                    None => (String::new(), rel_norm.clone()),
                };
                let client = ComfyClient::new(comfy_url);
                let primary_type = detected_type.unwrap_or_else(|| {
                    if folder_type.is_empty() {
                        "input".to_string()
                    } else {
                        folder_type.clone()
                    }
                });

                let mut try_types: Vec<String> = vec![primary_type];
                for fallback_t in ["input", "output", "temp"] {
                    if !try_types.iter().any(|t| t == fallback_t) {
                        try_types.push(fallback_t.to_string());
                    }
                }

                let mut last_err = String::new();
                for ftype in &try_types {
                    match client.get_view_bytes(&base_name, &subfolder, ftype).await {
                        Ok(bytes) => {
                            return Ok((
                                bytes,
                                format!("ComfyUI /view ({})", ftype),
                                None,
                                Some(ftype.clone()),
                            ));
                        }
                        Err(e) => {
                            last_err = e.to_string();
                        }
                    }
                }

                // 4) Bounded recursive filename search under configured input/output hint directories
                let hint_dirs: Vec<(String, String, PathBuf)> = [
                    ("input", "ComfyUI input サブフォルダ直接参照", &input_dir_hint),
                    ("output", "ComfyUI output サブフォルダ直接参照", &output_dir_hint),
                ]
                .into_iter()
                .filter(|(_, _, d)| !d.is_empty())
                .map(|(ft, l, d)| (ft.to_string(), l.to_string(), PathBuf::from(d)))
                .collect();

                if !hint_dirs.is_empty() && !base_name.is_empty() {
                    let target_name = base_name.clone();
                    let found = tokio::task::spawn_blocking(move || {
                        for (ft, label, root) in hint_dirs {
                            if let Some(p) = find_file_in_dir_bounded(&root, &target_name, 3, 5000) {
                                if let Ok(bytes) = std::fs::read(&p) {
                                    return Some((bytes, label, p, ft));
                                }
                            }
                        }
                        None
                    })
                    .await
                    .ok()
                    .flatten();

                    if let Some((bytes, label, p, ft)) = found {
                        return Ok((bytes, label, Some(p), Some(ft)));
                    }
                }

                Err(format!(
                    "{}（input/output/temp で未検出。設定画面で ComfyUI の input/output フォルダを指定するか「参照...」で直接指定できます）",
                    last_err
                ))
            }
            .await;

            match fetch_result {
                Ok((bytes, source_desc, local_opt, resolved_folder_type)) => {
                    let mime = guess_image_mime(&trimmed, &bytes);
                    let raw_clone = bytes.clone();
                    let label = trimmed.clone();
                    let decoded = tokio::task::spawn_blocking(move || {
                        decode_media_bytes(label, &bytes, false, local_opt)
                    })
                    .await;
                    match decoded {
                        Ok(Ok(media)) => {
                            let _ = tx.send(AppEvent::ReferenceImageLoaded {
                                node_id,
                                filename: trimmed,
                                resolved_folder_type,
                                source_desc,
                                mime,
                                raw_bytes: raw_clone,
                                media,
                            });
                        }
                        Ok(Err(e)) => {
                            let _ = tx.send(AppEvent::ReferenceImageError {
                                node_id,
                                filename: trimmed,
                                error: e.to_string(),
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(AppEvent::ReferenceImageError {
                                node_id,
                                filename: trimmed,
                                error: e.to_string(),
                            });
                        }
                    }
                }
                Err(error) => {
                    let _ = tx.send(AppEvent::ReferenceImageError {
                        node_id,
                        filename: trimmed,
                        error,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    pub fn pick_local_file_for_ref_slot(&mut self, node_id: String, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("画像ファイル", &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
            .pick_file()
        {
            let path_str = path.to_string_lossy().to_string();
            self.load_reference_image_slot(node_id, path_str, "input".to_string(), ctx);
        }
    }

    pub fn refresh_llm_models(&mut self, ctx: &egui::Context) {
        let base_url = self.settings_draft.llm_base_url.clone();
        let api_key = self.settings_draft.llm_api_key.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let client = LlmClient::new();
            let res = client
                .list_models(&base_url, &api_key)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::LlmModelsLoaded(res));
            ctx.request_repaint();
        });
    }

    pub fn send_llm_message(&mut self, ctx: &egui::Context) {
        if self.streaming_active {
            return;
        }
        let user_text = self.chat_input.trim().to_string();
        if user_text.is_empty() {
            return;
        }
        let Some(wf) = self.current_workflow.clone() else {
            self.set_error("先にツールバーからワークフローを選択してください。");
            return;
        };

        let images: Vec<LlmImageAttachment> = if wf.send_image_to_llm {
            self.selected_vision_images()
                .into_iter()
                .map(|(_, att)| att)
                .collect()
        } else {
            Vec::new()
        };
        let attach_image = !images.is_empty();

        // Snapshot prior history before appending the new user turn.
        let history = self.chat_messages.clone();
        if let Ok(saved_msg) =
            self.db
                .append_chat_message(wf.id, ChatRole::User, &user_text, "", attach_image)
        {
            self.chat_messages.push(saved_msg);
        }
        self.chat_input.clear();
        self.streaming_active = true;
        self.streaming_content.clear();
        self.streaming_reasoning.clear();

        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.llm_cancel_tx = Some(cancel_tx);

        let settings = self.settings.clone();
        let comfy_client = if settings.auto_free_comfy_before_llm {
            Some(ComfyClient::new(settings.comfy_base_url.clone()))
        } else {
            None
        };
        let req = LlmChatRequest {
            system_prompt: wf.system_prompt.clone(),
            history,
            user_message: user_text,
            images,
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        self.rt.spawn(async move {
            if let Some(cc) = comfy_client {
                let _ = cc.free_memory(true, true).await;
            }
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
            let fwd_tx = tx.clone();
            let fwd_ctx = ctx.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let _ = fwd_tx.send(AppEvent::LlmStream(ev));
                    fwd_ctx.request_repaint();
                }
            });
            let llm = LlmClient::new();
            if let Err(e) = llm.stream_chat(&settings, req, ev_tx, cancel_rx).await {
                let _ = tx.send(AppEvent::LlmStream(LlmStreamEvent::Error(e.to_string())));
                ctx.request_repaint();
            }
            let _ = forwarder.await;
        });
    }

    pub fn stop_llm_stream(&mut self) {
        if let Some(cancel) = self.llm_cancel_tx.take() {
            let _ = cancel.send(true);
        }
        if self.streaming_active {
            self.finalize_streaming_assistant_message();
            self.set_info("LLM 生成を停止しました。");
        }
    }

    fn finalize_streaming_assistant_message(&mut self) {
        self.streaming_active = false;
        self.llm_cancel_tx = None;
        let content = std::mem::take(&mut self.streaming_content);
        let reasoning = std::mem::take(&mut self.streaming_reasoning);
        if !content.trim().is_empty() || !reasoning.trim().is_empty() {
            if let Some(ref wf) = self.current_workflow {
                if let Ok(msg) = self.db.append_chat_message(
                    wf.id,
                    ChatRole::Assistant,
                    &content,
                    &reasoning,
                    false,
                ) {
                    self.chat_messages.push(msg);
                }
            }
        }
    }

    pub fn clear_chat_history(&mut self) {
        self.stop_llm_stream();
        if let Some(ref wf) = self.current_workflow {
            if let Err(e) = self.db.clear_chat_messages(wf.id) {
                self.set_error(format!("会話履歴の削除に失敗: {}", e));
            } else {
                self.chat_messages.clear();
                self.set_info("このワークフローの会話履歴をリセットしました。");
            }
        }
    }

    pub fn unload_llm(&mut self, ctx: &egui::Context) {
        let settings = self.settings.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.set_info(format!(
            "{} モデルをアンロード中...",
            settings.llm_engine.display_name()
        ));

        self.rt.spawn(async move {
            let llm = LlmClient::new();
            let res = llm.unload_model(&settings).await.map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::LlmUnloadFinished(res));
            ctx.request_repaint();
        });
    }

    pub fn free_comfy_memory(&mut self, ctx: &egui::Context) {
        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.set_info("ComfyUI モデル・VRAM キャッシュ解放中 (/free)...");

        self.rt.spawn(async move {
            let res = client
                .free_memory(true, true)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::ComfyFreeFinished(res));
            ctx.request_repaint();
        });
    }

    pub fn apply_extracted_prompts(&mut self, extracted: &ExtractedPrompts) {
        let Some(ref wf) = self.current_workflow else {
            return;
        };
        if wf.target_prompt_nodes.is_empty() {
            self.set_error(
                "対象プロンプトノードが未設定です。左ペインの「対象ノード設定」から選択してください。",
            );
            return;
        }
        let mut applied_count = 0usize;
        if let Some(ref pos) = extracted.positive {
            let target = wf
                .target_prompt_nodes
                .iter()
                .find(|n| n.role == PromptSlotRole::Positive)
                .or_else(|| wf.target_prompt_nodes.first());
            if let Some(slot) = target {
                let key = prompt_slot_key(&slot.node_id, &slot.field_name);
                self.current_prompt_values.insert(key, pos.clone());
                applied_count += 1;
            }
        }
        if let Some(ref neg) = extracted.negative {
            if let Some(slot) = wf
                .target_prompt_nodes
                .iter()
                .find(|n| n.role == PromptSlotRole::Negative)
            {
                let key = prompt_slot_key(&slot.node_id, &slot.field_name);
                self.current_prompt_values.insert(key, neg.clone());
                applied_count += 1;
            }
        }
        if applied_count > 0 {
            self.set_info(format!("{} 個のプロンプト欄へ適用しました。", applied_count));
        } else {
            self.set_error("適用先スロットが見つかりませんでした。");
        }
    }

    pub fn has_active_or_queued_jobs(&self) -> bool {
        self.running_prompt_id.is_some()
            || !self.pending_prompt_ids.is_empty()
            || self.comfy_queue_remaining > 0
            || self.submitting_count > 0
    }

    pub fn queued_display_count(&self) -> usize {
        self.comfy_queue_remaining
            .max(self.pending_prompt_ids.len())
            + self.submitting_count
    }

    fn refresh_execution_status_label(&mut self) {
        let q = self.queued_display_count();
        if let Some(ref node) = self.execution_node {
            if q > 1 {
                self.execution_status = format!("実行中 (Node {} / 残キュー {}件)", node, q);
            } else {
                self.execution_status = format!("実行中 (Node {})", node);
            }
        } else if q > 0 {
            self.execution_status = format!("キュー処理中 (残 {}件)", q);
        } else if let Some(ref fname) = self.last_output_filename {
            self.execution_status = format!("完了: {}", fname);
        } else {
            self.execution_status = "待機中".to_string();
        }
    }

    pub fn run_comfy_workflow(&mut self, ctx: &egui::Context) {
        let Some(wf) = self.current_workflow.clone() else {
            self.set_error("ワークフローが選択されていません。");
            return;
        };

        let base_api_prompt: serde_json::Value = if let Some(ref fb) = wf.fallback_api_json {
            match serde_json::from_str(fb) {
                Ok(v) => v,
                Err(e) => {
                    self.set_error(format!("紐付け済み API JSON のパースに失敗: {}", e));
                    return;
                }
            }
        } else if let Some(ref raw) = self.current_raw_workflow {
            match convert_ui_to_api(raw, &self.object_info) {
                Ok((api, warnings)) => {
                    if !warnings.is_empty() {
                        tracing::warn!("UI->API conversion warnings: {:?}", warnings);
                    }
                    api
                }
                Err(e) => {
                    self.set_error(format!(
                        "UI->API 変換に失敗しました（左ペインから API JSON または直近履歴を取り込んでください）: {}",
                        e
                    ));
                    return;
                }
            }
        } else {
            self.set_error("ワークフロー JSON がまだ読み込まれていません。");
            return;
        };

        let mut final_api_prompt = match apply_overrides_to_api_prompt(
            &base_api_prompt,
            &self.current_prompt_values,
            wf.seed_mode,
            wf.fixed_seed,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.set_error(format!("プロンプト・シード反映に失敗: {}", e));
                return;
            }
        };

        // Also inject any reference image selected from ComfyUI's dropdown list in this app
        // (syncing its resolved `input`/`output` folder type so nodes like LoadImageWithMetadataNode validate),
        // and bypass any reference image nodes marked as bypassed by the user.
        let mut image_overrides = BTreeMap::new();
        let mut bypassed_image_ids = HashSet::new();
        for slot in &self.ref_image_slots {
            if slot.bypassed {
                bypassed_image_ids.insert(slot.node_id.clone());
                continue;
            }
            if slot.selected_from_comfy_list && !slot.filename.trim().is_empty() {
                let key = prompt_slot_key(&slot.node_id, &slot.field_name);
                let ft = if slot.folder_type.is_empty() {
                    None
                } else {
                    Some(slot.folder_type.clone())
                };
                image_overrides.insert(
                    key,
                    ImageOverride {
                        filename: slot.filename.trim().to_string(),
                        folder_type: ft,
                    },
                );
            }
        }
        if !image_overrides.is_empty() {
            match apply_image_overrides_to_api_prompt(&final_api_prompt, &image_overrides) {
                Ok(v) => final_api_prompt = v,
                Err(e) => {
                    self.set_error(format!("参照画像の上書き反映に失敗: {}", e));
                    return;
                }
            }
        }
        if !bypassed_image_ids.is_empty() {
            match bypass_nodes_in_api_prompt(
                &final_api_prompt,
                &bypassed_image_ids,
                &self.object_info,
            ) {
                Ok(v) => final_api_prompt = v,
                Err(e) => {
                    self.set_error(format!("参照画像のバイパス処理に失敗: {}", e));
                    return;
                }
            }
        }

        self.ensure_ws_connected(ctx);
        let already_busy = self.has_active_or_queued_jobs();
        let should_unload_llm = self.settings.auto_unload_llm_before_comfy && !already_busy;
        self.submitting_count += 1;
        if !already_busy {
            self.execution_status = if should_unload_llm {
                "LLM アンロード中 → キュー投入待機...".to_string()
            } else {
                "ComfyUI キュー投入中...".to_string()
            };
        } else {
            self.refresh_execution_status_label();
        }

        let settings = self.settings.clone();
        let comfy_client = ComfyClient::new(settings.comfy_base_url.clone());
        let client_id = self.client_id.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        self.rt.spawn(async move {
            let mut unload_note = None;
            if should_unload_llm {
                let llm = LlmClient::new();
                match llm.unload_model(&settings).await {
                    Ok(msg) => unload_note = Some(msg),
                    Err(e) => {
                        tracing::warn!("Auto LLM unload before ComfyUI failed (continuing): {}", e);
                        unload_note = Some(format!("LLM 自動アンロード警告: {}", e));
                    }
                }
            }

            match comfy_client.queue_prompt(&final_api_prompt, &client_id).await {
                Ok(resp) => {
                    let _ = tx.send(AppEvent::ComfyPromptQueued {
                        prompt_id: resp.prompt_id,
                        unload_note,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::ComfyPromptSubmitError(e.to_string()));
                }
            }
            ctx.request_repaint();
        });
    }

    pub fn interrupt_comfy(&mut self, ctx: &egui::Context) {
        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client.interrupt().await.map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::ComfyInterruptFinished(res));
            ctx.request_repaint();
        });
    }

    pub fn import_fallback_api_from_history(&mut self, ctx: &egui::Context) {
        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.set_info("直近の ComfyUI 実行履歴から API グラフを取得中...");
        self.rt.spawn(async move {
            let res = match client.get_latest_history_api_prompt().await {
                Ok(Some(v)) => Ok(v),
                Ok(None) => Err(
                    "実行履歴に API グラフが見つかりませんでした。先に ComfyUI Web UI で 1 回実行してください。"
                        .to_string(),
                ),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(AppEvent::FallbackApiImported(res));
            ctx.request_repaint();
        });
    }

    pub fn import_fallback_api_from_file(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("ComfyUI API JSON", &["json"])
            .pick_file()
        {
            match std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|s| {
                    serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())
                }) {
                Ok(val) => {
                    self.apply_imported_fallback_api(val);
                }
                Err(e) => self.set_error(format!("API JSON の読み込みに失敗: {}", e)),
            }
        }
    }

    fn apply_imported_fallback_api(&mut self, api_json: serde_json::Value) {
        if let Some(ref mut wf) = self.current_workflow {
            if let Ok(pretty) = serde_json::to_string(&api_json) {
                wf.fallback_api_json = Some(pretty);
                self.persist_current_workflow();
                let insp = inspect_workflow(&api_json, Some(&self.object_info));
                self.current_inspection = Some(insp);
                self.set_info(
                    "フォールバック用 API フォーマット JSON をワークフローに紐付けました。",
                );
            }
        }
    }

    pub fn save_current_prompt_to_db(&mut self) {
        let Some(ref wf) = self.current_workflow else {
            return;
        };
        let title = if self.save_title.trim().is_empty() {
            format!("Prompt {}", chrono::Local::now().format("%m/%d %H:%M"))
        } else {
            self.save_title.trim().to_string()
        };
        let tags: Vec<String> = self
            .save_tags_csv
            .split(|c| c == ',' || c == '、')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        match self.db.save_prompt(
            wf.id,
            &title,
            &self.current_prompt_values,
            self.save_memo_ja.trim(),
            &tags,
            self.last_output_filename.as_deref(),
        ) {
            Ok(_) => {
                self.save_dialog_open = false;
                self.save_title.clear();
                self.save_memo_ja.clear();
                self.save_tags_csv.clear();
                self.reload_saved_prompts();
                self.set_info(format!("プロンプト「{}」を DB に保存しました。", title));
            }
            Err(e) => self.set_error(format!("プロンプト保存エラー: {}", e)),
        }
    }

    pub fn load_saved_prompt(&mut self, item: &SavedPrompt) {
        for (k, v) in &item.prompts {
            self.current_prompt_values.insert(k.clone(), v.clone());
        }
        self.set_info(format!(
            "保存済みプロンプト「{}」を読み込みました。",
            item.title
        ));
    }

    fn fetch_and_decode_latest_output(
        &mut self,
        prompt_id: String,
        fallback_outputs: Vec<OutputMediaRef>,
        ctx: &egui::Context,
    ) {
        let client = ComfyClient::new(self.settings.comfy_base_url.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        self.rt.spawn(async move {
            let mut outputs = client
                .get_history_outputs(&prompt_id)
                .await
                .unwrap_or_default();
            if outputs.is_empty() {
                outputs = fallback_outputs;
            }
            let chosen = outputs
                .iter()
                .rev()
                .find(|o| o.is_video)
                .or_else(|| outputs.last())
                .cloned();

            let Some(item) = chosen else {
                let _ = tx.send(AppEvent::OutputMediaError(
                    "実行は完了しましたが、プレビュー可能な出力ファイルが見つかりませんでした。"
                        .to_string(),
                ));
                ctx.request_repaint();
                return;
            };

            match client
                .get_view_bytes(&item.filename, &item.subfolder, &item.folder_type)
                .await
            {
                Ok(bytes) => {
                    let cache_dir = Self::preview_cache_dir();
                    // Keep preview cache lean (single latest item): remove older cached files before saving new one.
                    if let Ok(entries) = std::fs::read_dir(&cache_dir) {
                        for entry in entries.flatten() {
                            let p = entry.path();
                            if p.is_file() {
                                let _ = std::fs::remove_file(&p);
                            }
                        }
                    }
                    let cache_path = cache_dir.join(&item.filename);
                    let label = item.filename.clone();
                    let filename = item.filename.clone();
                    let is_video = item.is_video;
                    let decoded = tokio::task::spawn_blocking(move || {
                        decode_media_bytes(label, &bytes, is_video, Some(cache_path))
                    })
                    .await;
                    match decoded {
                        Ok(Ok(media)) => {
                            let _ = tx.send(AppEvent::OutputMediaDecoded { media, filename });
                        }
                        Ok(Err(e)) => {
                            let _ = tx.send(AppEvent::OutputMediaError(e.to_string()));
                        }
                        Err(e) => {
                            let _ = tx.send(AppEvent::OutputMediaError(e.to_string()));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::OutputMediaError(format!(
                        "出力ファイル取得失敗: {}",
                        e
                    )));
                }
            }
            ctx.request_repaint();
        });
    }

    // --------------------------------------------------------- Event handling

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::ComfyRefreshed {
                    connected,
                    workflows,
                    object_info,
                    error,
                } => {
                    self.comfy_busy = false;
                    self.comfy_connected = connected;
                    self.available_workflows = workflows;
                    if let Some(oi) = object_info {
                        self.object_info = oi;
                    }
                    if connected {
                        self.set_info(format!(
                            "ComfyUI 接続完了（ワークフロー {} 件 / ノード定義 {} 件）",
                            self.available_workflows.len(),
                            self.object_info.len()
                        ));
                    } else if let Some(err) = error {
                        self.set_error(format!("ComfyUI に接続できません: {}", err));
                    }
                }
                AppEvent::WorkflowLoaded {
                    comfy_path,
                    raw_json,
                } => {
                    if self.selected_workflow_path.as_deref() != Some(&comfy_path) {
                        continue;
                    }
                    let oi_ref = if self.object_info.is_empty() {
                        None
                    } else {
                        Some(&self.object_info)
                    };
                    let inspection = inspect_workflow(&raw_json, oi_ref);
                    self.current_raw_workflow = Some(raw_json);

                    // Populate ALL discovered image-input nodes and kick off parallel loading.
                    self.ref_image_slots.clear();
                    self.zoomed_ref_node_id = None;
                    self.pinned_graph_node_id = None;
                    let mut to_load: Vec<(String, String, String)> = Vec::new();
                    for img_node in &inspection.image_nodes {
                        self.ref_image_slots.push(RefImageSlot::new(
                            img_node.node_id.clone(),
                            img_node.title.clone(),
                            img_node.class_type.clone(),
                            img_node.field_name.clone(),
                            img_node.current_filename.clone(),
                            img_node.folder_type.clone(),
                            img_node.available_files.clone(),
                            img_node.downstream_connections.clone(),
                        ));
                        if !img_node.current_filename.trim().is_empty() {
                            to_load.push((
                                img_node.node_id.clone(),
                                img_node.current_filename.clone(),
                                img_node.folder_type.clone(),
                            ));
                        }
                    }

                    let mut record_changed = false;
                    if let Some(ref mut wf) = self.current_workflow {
                        if wf.target_image_node_id.is_none() {
                            if let Some(first_img) = inspection.image_nodes.first() {
                                wf.target_image_node_id = Some(first_img.node_id.clone());
                                record_changed = true;
                            }
                        }

                        if wf.target_prompt_nodes.is_empty() {
                            for p in inspection.prompt_nodes.iter().take(2) {
                                wf.target_prompt_nodes.push(TargetPromptNode {
                                    node_id: p.node_id.clone(),
                                    field_name: p.field_name.clone(),
                                    label: format!("{} (Node {})", p.title, p.node_id),
                                    role: p.suggested_role,
                                });
                            }
                            if !wf.target_prompt_nodes.is_empty() {
                                record_changed = true;
                            }
                        }

                        self.current_prompt_values.clear();
                        for slot in &wf.target_prompt_nodes {
                            let key = prompt_slot_key(&slot.node_id, &slot.field_name);
                            let initial_text = inspection
                                .prompt_nodes
                                .iter()
                                .find(|p| p.node_id == slot.node_id)
                                .map(|p| p.current_text.clone())
                                .unwrap_or_default();
                            self.current_prompt_values.insert(key, initial_text);
                        }
                    }

                    self.current_inspection = Some(inspection);
                    if record_changed {
                        self.persist_current_workflow();
                    }
                    for (nid, fname, ftype) in to_load {
                        self.load_reference_image_slot(nid, fname, ftype, ctx);
                    }
                    self.set_info(format!(
                        "ワークフロー「{}」を読み込みました（画像入力 {} 件）。",
                        comfy_path,
                        self.ref_image_slots.len()
                    ));
                }
                AppEvent::WorkflowLoadError { comfy_path, error } => {
                    self.set_error(format!(
                        "ワークフロー「{}」の読込に失敗: {}",
                        comfy_path, error
                    ));
                }
                AppEvent::ReferenceImageLoaded {
                    node_id,
                    filename,
                    resolved_folder_type,
                    source_desc,
                    mime,
                    raw_bytes,
                    media,
                } => {
                    if let Some(slot) = self.ref_image_slots.iter_mut().find(|s| s.node_id == node_id) {
                        slot.loading = false;
                        slot.error = None;
                        slot.filename = filename;
                        if let Some(ft) = resolved_folder_type {
                            slot.folder_type = ft;
                        }
                        slot.source_desc = source_desc;
                        slot.raw = Some((mime, raw_bytes));
                        slot.player.set_media(media);
                    }
                }
                AppEvent::ReferenceImageError {
                    node_id,
                    filename,
                    error,
                } => {
                    if let Some(slot) = self.ref_image_slots.iter_mut().find(|s| s.node_id == node_id) {
                        slot.loading = false;
                        slot.error = Some(error.clone());
                    }
                    self.set_error(format!(
                        "参照画像 (Node {} / 「{}」) の取得に失敗: {}",
                        node_id, filename, error
                    ));
                }
                AppEvent::LlmModelsLoaded(res) => match res {
                    Ok(models) => {
                        self.available_llm_models = models;
                        if self.settings_draft.llm_model.is_empty() {
                            if let Some(first) = self.available_llm_models.first() {
                                self.settings_draft.llm_model = first.clone();
                            }
                        }
                        self.set_info(format!(
                            "LLM モデル一覧を取得しました（{} 件）",
                            self.available_llm_models.len()
                        ));
                    }
                    Err(e) => self.set_error(format!("LLM モデル一覧取得失敗: {}", e)),
                },
                AppEvent::LlmStream(ev) => match ev {
                    LlmStreamEvent::ReasoningDelta(d) => {
                        self.streaming_reasoning.push_str(&d);
                    }
                    LlmStreamEvent::ContentDelta(d) => {
                        self.streaming_content.push_str(&d);
                    }
                    LlmStreamEvent::Done => {
                        self.finalize_streaming_assistant_message();
                    }
                    LlmStreamEvent::Error(e) => {
                        self.finalize_streaming_assistant_message();
                        self.set_error(format!("LLM エラー: {}", e));
                    }
                },
                AppEvent::LlmUnloadFinished(res) => match res {
                    Ok(msg) => self.set_info(msg),
                    Err(e) => self.set_error(format!("LLM アンロード失敗: {}", e)),
                },
                AppEvent::ComfyFreeFinished(res) => match res {
                    Ok(()) => {
                        self.set_info("ComfyUI のモデル・VRAM キャッシュを解放しました (/free)。")
                    }
                    Err(e) => self.set_error(format!("ComfyUI メモリ解放失敗: {}", e)),
                },
                AppEvent::ComfyPromptQueued {
                    prompt_id,
                    unload_note,
                } => {
                    self.submitting_count = self.submitting_count.saturating_sub(1);
                    if !self.pending_prompt_ids.contains(&prompt_id) {
                        self.pending_prompt_ids.push_back(prompt_id.clone());
                    }
                    let q_count = self.queued_display_count();
                    self.refresh_execution_status_label();
                    if let Some(note) = unload_note {
                        self.set_info(format!(
                            "{} / キューへ追加しました (待機・実行中 {}件)",
                            note, q_count
                        ));
                    } else {
                        self.set_info(format!(
                            "ComfyUI キューへ追加しました (ID: {} / 残 {}件)",
                            &prompt_id[..prompt_id.len().min(8)],
                            q_count
                        ));
                    }
                }
                AppEvent::ComfyPromptSubmitError(e) => {
                    self.submitting_count = self.submitting_count.saturating_sub(1);
                    self.refresh_execution_status_label();
                    self.set_error(format!("ComfyUI 実行投入エラー: {}", e));
                }
                AppEvent::ComfyInterruptFinished(res) => match res {
                    Ok(()) => {
                        self.running_prompt_id = None;
                        self.execution_node = None;
                        self.execution_progress = None;
                        self.refresh_execution_status_label();
                        self.set_info("実行中の ComfyUI ジョブを中断しました。");
                    }
                    Err(e) => self.set_error(format!("中断に失敗: {}", e)),
                },
                AppEvent::ComfyWs(ws_ev) => match ws_ev {
                    ComfyWsEvent::Status { queue_remaining } => {
                        self.comfy_queue_remaining = queue_remaining;
                        if queue_remaining == 0 && self.running_prompt_id.is_none() {
                            self.execution_node = None;
                            self.execution_progress = None;
                        }
                        self.refresh_execution_status_label();
                    }
                    ComfyWsEvent::ExecutionStart { prompt_id } => {
                        if self.pending_prompt_ids.contains(&prompt_id) {
                            self.running_prompt_id = Some(prompt_id);
                            self.execution_progress = None;
                            self.execution_node = None;
                            self.refresh_execution_status_label();
                        }
                    }
                    ComfyWsEvent::Executing { prompt_id, node } => {
                        let is_ours = self.pending_prompt_ids.contains(&prompt_id)
                            || self.running_prompt_id.as_deref() == Some(&prompt_id);
                        if is_ours {
                            match node {
                                Some(node_id) => {
                                    self.running_prompt_id = Some(prompt_id);
                                    self.execution_node = Some(node_id);
                                    self.refresh_execution_status_label();
                                }
                                None => {
                                    // One queued job finished! Remove it and fetch its output to overwrite preview.
                                    self.pending_prompt_ids.retain(|id| id != &prompt_id);
                                    if self.running_prompt_id.as_deref() == Some(&prompt_id) {
                                        self.running_prompt_id = None;
                                    }
                                    self.execution_progress = None;
                                    self.execution_node = None;
                                    let fb = self
                                        .pending_outputs_by_prompt
                                        .remove(&prompt_id)
                                        .unwrap_or_default();
                                    self.execution_status = "完了・出力取得中...".to_string();
                                    self.fetch_and_decode_latest_output(prompt_id, fb, ctx);
                                }
                            }
                        }
                    }
                    ComfyWsEvent::Progress {
                        prompt_id,
                        node,
                        value,
                        max,
                    } => {
                        let matches = match prompt_id.as_deref() {
                            None => self.has_active_or_queued_jobs(),
                            Some(pid) => {
                                self.running_prompt_id.as_deref() == Some(pid)
                                    || self.pending_prompt_ids.iter().any(|id| id == pid)
                            }
                        };
                        if matches {
                            self.execution_progress = Some((value, max));
                            if let Some(n) = node {
                                self.execution_node = Some(n);
                            }
                            self.refresh_execution_status_label();
                        }
                    }
                    ComfyWsEvent::Executed {
                        prompt_id,
                        outputs,
                        ..
                    } => {
                        if self.pending_prompt_ids.contains(&prompt_id)
                            || self.running_prompt_id.as_deref() == Some(&prompt_id)
                        {
                            self.pending_outputs_by_prompt
                                .entry(prompt_id)
                                .or_default()
                                .extend(outputs);
                        }
                    }
                    ComfyWsEvent::ExecutionError {
                        prompt_id,
                        node_id,
                        node_type,
                        exception_message,
                    } => {
                        if self.pending_prompt_ids.contains(&prompt_id)
                            || self.running_prompt_id.as_deref() == Some(&prompt_id)
                        {
                            self.pending_prompt_ids.retain(|id| id != &prompt_id);
                            self.pending_outputs_by_prompt.remove(&prompt_id);
                            if self.running_prompt_id.as_deref() == Some(&prompt_id) {
                                self.running_prompt_id = None;
                            }
                            self.execution_node = None;
                            self.execution_progress = None;
                            self.refresh_execution_status_label();
                            self.set_error(format!(
                                "ComfyUI 実行エラー (Node {:?} {:?}): {}",
                                node_id, node_type, exception_message
                            ));
                        }
                    }
                    ComfyWsEvent::ExecutionInterrupted { prompt_id } => {
                        if let Some(pid) = prompt_id {
                            self.pending_prompt_ids.retain(|id| id != &pid);
                            self.pending_outputs_by_prompt.remove(&pid);
                            if self.running_prompt_id.as_deref() == Some(&pid) {
                                self.running_prompt_id = None;
                            }
                        } else {
                            self.running_prompt_id = None;
                        }
                        self.execution_node = None;
                        self.execution_progress = None;
                        self.refresh_execution_status_label();
                    }
                    ComfyWsEvent::BinaryPreview { bytes } => {
                        if self.has_active_or_queued_jobs() {
                            if let Ok(media) =
                                decode_media_bytes("途中プレビュー".into(), &bytes, false, None)
                            {
                                self.result_player.set_media(media);
                            }
                        }
                    }
                },
                AppEvent::ComfyWsDisconnected(_msg) => {
                    self.ws_connected = false;
                }
                AppEvent::OutputMediaDecoded { media, filename } => {
                    self.last_output_filename = Some(filename.clone());
                    self.result_player.set_media(media);
                    self.refresh_preview_cache_stats();
                    self.refresh_execution_status_label();
                    self.set_info(format!("結果プレビューを更新しました: {}", filename));
                }
                AppEvent::OutputMediaError(e) => {
                    self.execution_status = "出力表示エラー".to_string();
                    self.set_error(e);
                }
                AppEvent::FallbackApiImported(res) => match res {
                    Ok(v) => self.apply_imported_fallback_api(v),
                    Err(e) => self.set_error(e),
                },
            }
        }
    }
}

impl eframe::App for ComfyPromptStudioApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let chat_focused = ctx.memory(|m| m.has_focus(ui::ime::chat_composer_id()));
        self.ime_guard
            .filter_raw_input(raw_input, chat_focused, std::time::Instant::now());
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.initial_refresh_done {
            self.initial_refresh_done = true;
            self.refresh_preview_cache_stats();
            self.refresh_comfy(ctx);
        }

        self.drain_events(ctx);

        // Top toolbar
        ui::toolbar::show_toolbar(self, ctx);

        // Status bar at bottom
        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(26.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some((ref msg, is_err)) = self.status_banner {
                        let color = if is_err {
                            egui::Color32::from_rgb(235, 95, 95)
                        } else {
                            egui::Color32::from_rgb(130, 210, 160)
                        };
                        ui.colored_label(color, msg);
                    } else {
                        ui.weak("準備完了 — ワークフローを選択してプロンプトを検討してください");
                    }
                });
            });

        // Left Pane: Multiple Reference Images, Target Node Config, Saved Prompts (DB)
        egui::SidePanel::left("left_workflow_panel")
            .resizable(true)
            .default_width(340.0)
            .width_range(260.0..=620.0)
            .show(ctx, |ui| {
                ui::left_panel::show_left_panel(self, ctx, ui);
            });

        // Right Pane: Prompt editors, Seed, ComfyUI Run/Interrupt, Single Result Preview
        egui::SidePanel::right("right_execution_panel")
            .resizable(true)
            .default_width(470.0)
            .width_range(340.0..=780.0)
            .show(ctx, |ui| {
                ui::right_panel::show_right_panel(self, ctx, ui);
            });

        // Center Pane: Local LLM (Strata) Multi-turn Chat
        egui::CentralPanel::default().show(ctx, |ui| {
            ui::chat_panel::show_chat_panel(self, ctx, ui);
        });

        // Optional zoomed preview window for a reference image
        if let Some(zoom_id) = self.zoomed_ref_node_id.clone() {
            let mut open = true;
            let title = self
                .ref_image_slots
                .iter()
                .find(|s| s.node_id == zoom_id)
                .map(|s| format!("参照画像プレビュー — {} (Node {})", s.title, s.node_id))
                .unwrap_or_else(|| "参照画像プレビュー".to_string());
            egui::Window::new(title)
                .open(&mut open)
                .resizable(true)
                .default_size([720.0, 560.0])
                .show(ctx, |ui| {
                    if let Some(slot) = self
                        .ref_image_slots
                        .iter_mut()
                        .find(|s| s.node_id == zoom_id)
                    {
                        let max_sz = egui::vec2(
                            ui.available_width().max(120.0),
                            (ui.available_height() - 28.0).max(120.0),
                        );
                        if let Some(tex) = slot.player.update_and_texture(ctx) {
                            ui::draw_fitted_texture(ui, tex, max_sz);
                            let sz = tex.size();
                            ui.weak(format!(
                                "{} ({}x{}) [{}]",
                                slot.filename, sz[0], sz[1], slot.source_desc
                            ));
                        }
                    }
                });
            if !open {
                self.zoomed_ref_node_id = None;
            }
        }

        // Settings modal window
        if self.settings_open {
            ui::settings_modal::show_settings_modal(self, ctx);
        }

        // About modal window
        if self.about_open {
            ui::about_modal::show_about_modal(self, ctx);
        }
    }
}
