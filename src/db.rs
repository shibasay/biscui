//! SQLite persistence layer: settings, workflows, saved prompts, and chat messages.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use directories::ProjectDirs;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json;

use crate::models::{
    AppSettings, ChatMessage, ChatRole, SavedPrompt, SeedMode, TargetPromptNode, WorkflowRecord,
};

pub struct AppDb {
    conn: Connection,
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// Legacy SQLite database path from before the app was renamed to BISCUI.
pub fn legacy_db_path() -> PathBuf {
    ProjectDirs::from("com", "comfyui", "ComfyUIPromptStudio")
        .map(|dirs| dirs.data_local_dir().join("comfyui_prompt_studio.db"))
        .unwrap_or_else(|| PathBuf::from("comfyui_prompt_studio.db"))
}

/// Copy a legacy SQLite database (plus optional `-wal` / `-shm` sidecar files)
/// into `new_path` when `new_path` does not yet exist and `legacy_path` does.
/// Keeps `legacy_path` intact as a backup.
pub fn migrate_legacy_db_if_needed(legacy_path: &Path, new_path: &Path) -> bool {
    if new_path.exists() || !legacy_path.is_file() {
        return false;
    }
    if let Some(parent) = new_path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    if fs::copy(legacy_path, new_path).is_err() {
        return false;
    }
    for suffix in ["-wal", "-shm"] {
        let mut legacy_side = legacy_path.as_os_str().to_os_string();
        legacy_side.push(suffix);
        let legacy_side = PathBuf::from(legacy_side);
        if legacy_side.is_file() {
            let mut new_side = new_path.as_os_str().to_os_string();
            new_side.push(suffix);
            let _ = fs::copy(&legacy_side, PathBuf::from(new_side));
        }
    }
    true
}

/// Default SQLite database path for BISCUI (auto-migrating any legacy DB on first launch).
pub fn default_db_path() -> PathBuf {
    let new_path = ProjectDirs::from("com", "biscui", "BISCUI")
        .map(|dirs| dirs.data_local_dir().join("biscui.db"))
        .unwrap_or_else(|| PathBuf::from("biscui.db"));
    let legacy = legacy_db_path();
    if migrate_legacy_db_if_needed(&legacy, &new_path) {
        tracing::info!(
            "Migrated legacy database from {:?} to {:?}",
            legacy,
            new_path
        );
    }
    new_path
}

impl AppDb {
    /// Open (or create) a SQLite database at `path`, creating parent dirs if needed.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create directory {:?}", parent))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite database {:?}", path))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        let db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    /// Open an ephemeral in-memory SQLite database (mainly for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS workflows (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                comfy_path TEXT NOT NULL UNIQUE,
                display_name TEXT NOT NULL,
                system_prompt TEXT NOT NULL,
                target_image_node_id TEXT,
                target_prompt_nodes_json TEXT NOT NULL,
                fallback_api_json TEXT,
                send_image_to_llm INTEGER NOT NULL DEFAULT 0,
                seed_mode TEXT NOT NULL DEFAULT 'randomize',
                fixed_seed INTEGER NOT NULL DEFAULT 0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS saved_prompts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workflow_id INTEGER NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                prompts_json TEXT NOT NULL,
                memo_ja TEXT NOT NULL DEFAULT '',
                tags_json TEXT NOT NULL DEFAULT '[]',
                is_favorite INTEGER NOT NULL DEFAULT 0,
                last_output_filename TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chat_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workflow_id INTEGER NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                reasoning_content TEXT NOT NULL DEFAULT '',
                included_image INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_saved_prompts_workflow_id
                ON saved_prompts(workflow_id);
            CREATE INDEX IF NOT EXISTS idx_chat_messages_workflow_id
                ON chat_messages(workflow_id);
            "#,
        )?;
        // Safe migration for existing databases created before `is_favorite` was added.
        let _ = self.conn.execute(
            "ALTER TABLE workflows ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0",
            [],
        );
        Ok(())
    }

    // ---------------------------------------------------------------- Settings

    pub fn load_settings(&self) -> Result<AppSettings> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params!["app_settings"],
                |row| row.get(0),
            )
            .optional()?;
        match value {
            Some(json) => serde_json::from_str(&json)
                .map(|s: AppSettings| s)
                .map_err(|e| anyhow::anyhow!("Failed to deserialize settings: {}", e)),
            None => Ok(AppSettings::default()),
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params!["app_settings", json],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------------- Workflows

    /// Fetch or create the workflow record for `comfy_path`, deriving defaults.
    pub fn get_or_create_workflow(&self, comfy_path: &str) -> Result<WorkflowRecord> {
        let existing = self.get_workflow_by_path(comfy_path)?;
        if let Some(record) = existing {
            return Ok(record);
        }

        let display_name = Path::new(comfy_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| comfy_path.to_string());

        let nodes_json = serde_json::to_string(&Vec::<TargetPromptNode>::new())?;
        let now = now_rfc3339();

        self.conn.execute(
            "INSERT INTO workflows (
                comfy_path, display_name, system_prompt, target_image_node_id,
                target_prompt_nodes_json, fallback_api_json, send_image_to_llm,
                seed_mode, fixed_seed, updated_at
             ) VALUES (?1, ?2, ?3, NULL, ?4, NULL, 0, 'randomize', 0, ?5)",
            params![
                comfy_path,
                display_name,
                WorkflowRecord::default_system_prompt(),
                nodes_json,
                now,
            ],
        )?;

        self.get_workflow_by_path(comfy_path)?
            .with_context(|| format!("Failed to fetch newly created workflow {}", comfy_path))
    }

    pub fn get_workflow_by_path(&self, comfy_path: &str) -> Result<Option<WorkflowRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, comfy_path, display_name, system_prompt, target_image_node_id,
                    target_prompt_nodes_json, fallback_api_json, send_image_to_llm,
                    seed_mode, fixed_seed, is_favorite, updated_at
             FROM workflows WHERE comfy_path = ?1",
        )?;
        stmt.query_row(params![comfy_path], Self::workflow_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn list_workflows(&self) -> Result<Vec<WorkflowRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, comfy_path, display_name, system_prompt, target_image_node_id,
                    target_prompt_nodes_json, fallback_api_json, send_image_to_llm,
                    seed_mode, fixed_seed, is_favorite, updated_at
             FROM workflows ORDER BY is_favorite DESC, updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], Self::workflow_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_favorite_workflow_paths(&self) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT comfy_path FROM workflows WHERE is_favorite = 1")?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        Ok(rows)
    }

    pub fn toggle_workflow_favorite(&self, comfy_path: &str) -> Result<bool> {
        let mut wf = self.get_or_create_workflow(comfy_path)?;
        wf.is_favorite = !wf.is_favorite;
        self.update_workflow(&wf)?;
        Ok(wf.is_favorite)
    }

    pub fn update_workflow(&self, record: &WorkflowRecord) -> Result<()> {
        let nodes_json = serde_json::to_string(&record.target_prompt_nodes)?;
        self.conn.execute(
            "UPDATE workflows SET
                display_name = ?1,
                system_prompt = ?2,
                target_image_node_id = ?3,
                target_prompt_nodes_json = ?4,
                fallback_api_json = ?5,
                send_image_to_llm = ?6,
                seed_mode = ?7,
                fixed_seed = ?8,
                is_favorite = ?9,
                updated_at = ?10
             WHERE id = ?11",
            params![
                record.display_name,
                record.system_prompt,
                record.target_image_node_id,
                nodes_json,
                record.fallback_api_json,
                record.send_image_to_llm,
                seed_mode_to_str(record.seed_mode),
                record.fixed_seed as i64,
                record.is_favorite,
                now_rfc3339(),
                record.id,
            ],
        )?;
        Ok(())
    }

    fn workflow_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowRecord> {
        let nodes_json: String = row.get(5)?;
        let target_prompt_nodes: Vec<TargetPromptNode> =
            serde_json::from_str(&nodes_json).unwrap_or_default();
        let seed_mode: String = row.get(8)?;
        let send_image_to_llm: i64 = row.get(7)?;
        let is_favorite: i64 = row.get(10)?;
        Ok(WorkflowRecord {
            id: row.get(0)?,
            comfy_path: row.get(1)?,
            display_name: row.get(2)?,
            system_prompt: row.get(3)?,
            target_image_node_id: row.get(4)?,
            target_prompt_nodes,
            fallback_api_json: row.get(6)?,
            send_image_to_llm: send_image_to_llm != 0,
            seed_mode: str_to_seed_mode(&seed_mode),
            fixed_seed: row.get::<_, i64>(9)? as u64,
            is_favorite: is_favorite != 0,
            updated_at: row.get(11)?,
        })
    }

    // ---------------------------------------------------------------- Saved prompts

    pub fn save_prompt(
        &self,
        workflow_id: i64,
        title: &str,
        prompts: &BTreeMap<String, String>,
        memo_ja: &str,
        tags: &[String],
        last_output_filename: Option<&str>,
    ) -> Result<SavedPrompt> {
        let prompts_json = serde_json::to_string(prompts)?;
        let tags_json = serde_json::to_string(tags)?;
        let now = now_rfc3339();
        self.conn.execute(
            "INSERT INTO saved_prompts (
                workflow_id, title, prompts_json, memo_ja, tags_json,
                is_favorite, last_output_filename, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?7)",
            params![
                workflow_id,
                title,
                prompts_json,
                memo_ja,
                tags_json,
                last_output_filename,
                now,
            ],
        )?;
        let id = self.conn.last_insert_rowid();

        Ok(SavedPrompt {
            id,
            workflow_id,
            title: title.to_string(),
            prompts: prompts.clone(),
            memo_ja: memo_ja.to_string(),
            tags: tags.to_vec(),
            is_favorite: false,
            last_output_filename: last_output_filename.map(|s| s.to_string()),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn update_saved_prompt(&self, item: &SavedPrompt) -> Result<()> {
        let prompts_json = serde_json::to_string(&item.prompts)?;
        let tags_json = serde_json::to_string(&item.tags)?;
        self.conn.execute(
            "UPDATE saved_prompts SET
                title = ?1,
                prompts_json = ?2,
                memo_ja = ?3,
                tags_json = ?4,
                is_favorite = ?5,
                last_output_filename = ?6,
                updated_at = ?7
             WHERE id = ?8",
            params![
                item.title,
                prompts_json,
                item.memo_ja,
                tags_json,
                item.is_favorite,
                item.last_output_filename,
                now_rfc3339(),
                item.id,
            ],
        )?;
        Ok(())
    }

    /// Toggle the favorite flag for a saved prompt; returns the new state.
    pub fn toggle_prompt_favorite(&self, prompt_id: i64) -> Result<bool> {
        let new_state = !self.get_saved_prompt_favorite(prompt_id)?;
        self.conn.execute(
            "UPDATE saved_prompts SET is_favorite = ?1 WHERE id = ?2",
            params![new_state, prompt_id],
        )?;
        Ok(new_state)
    }

    fn get_saved_prompt_favorite(&self, prompt_id: i64) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT is_favorite FROM saved_prompts WHERE id = ?1",
                params![prompt_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(|v| v != 0)
            .ok_or_else(|| anyhow::anyhow!("Saved prompt {} not found", prompt_id))
    }

    pub fn delete_saved_prompt(&self, prompt_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM saved_prompts WHERE id = ?1",
            params![prompt_id],
        )?;
        Ok(())
    }

    pub fn list_saved_prompts(
        &self,
        workflow_id: i64,
        query: &str,
        favorites_only: bool,
    ) -> Result<Vec<SavedPrompt>> {
        let sql = format!(
            "SELECT id, workflow_id, title, prompts_json, memo_ja, tags_json,
                    is_favorite, last_output_filename, created_at, updated_at
             FROM saved_prompts
             WHERE workflow_id = ?1{}
             ORDER BY is_favorite DESC, updated_at DESC, id DESC",
            if favorites_only { " AND is_favorite = 1" } else { "" }
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut out = Vec::new();
        let q = query.trim().to_lowercase();
        let rows = stmt.query_map(params![workflow_id], Self::saved_prompt_row)?;
        for row in rows {
            let item = row?;
            if !q.is_empty() && !saved_prompt_matches_query(&item, &q) {
                continue;
            }
            out.push(item);
        }
        Ok(out)
    }

    fn saved_prompt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SavedPrompt> {
        let prompts_json: String = row.get(3)?;
        let tags_json: String = row.get(5)?;
        let favorites: i64 = row.get(6)?;
        Ok(SavedPrompt {
            id: row.get(0)?,
            workflow_id: row.get(1)?,
            title: row.get(2)?,
            prompts: serde_json::from_str(&prompts_json).unwrap_or_default(),
            memo_ja: row.get(4)?,
            tags: serde_json::from_str(&tags_json).unwrap_or_default(),
            is_favorite: favorites != 0,
            last_output_filename: row.get(7)?,
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
        })
    }

    // ---------------------------------------------------------------- Chat messages

    pub fn append_chat_message(
        &self,
        workflow_id: i64,
        role: ChatRole,
        content: &str,
        reasoning_content: &str,
        included_image: bool,
    ) -> Result<ChatMessage> {
        let now = now_rfc3339();
        self.conn.execute(
            "INSERT INTO chat_messages (
                workflow_id, role, content, reasoning_content, included_image, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                workflow_id,
                role.as_str(),
                content,
                reasoning_content,
                included_image,
                now,
            ],
        )?;
        let id = self.conn.last_insert_rowid();

        Ok(ChatMessage {
            id,
            workflow_id,
            role,
            content: content.to_string(),
            reasoning_content: reasoning_content.to_string(),
            included_image,
            created_at: now,
        })
    }

    pub fn list_chat_messages(&self, workflow_id: i64) -> Result<Vec<ChatMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, workflow_id, role, content, reasoning_content, included_image, created_at
             FROM chat_messages WHERE workflow_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map(params![workflow_id], Self::chat_message_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn clear_chat_messages(&self, workflow_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM chat_messages WHERE workflow_id = ?1",
            params![workflow_id],
        )?;
        Ok(())
    }

    fn chat_message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatMessage> {
        let role: String = row.get(2)?;
        let included_image: i64 = row.get(5)?;
        Ok(ChatMessage {
            id: row.get(0)?,
            workflow_id: row.get(1)?,
            role: ChatRole::from_str_lossy(&role),
            content: row.get(3)?,
            reasoning_content: row.get(4)?,
            included_image: included_image != 0,
            created_at: row.get(6)?,
        })
    }
}

fn seed_mode_to_str(mode: SeedMode) -> &'static str {
    match mode {
        SeedMode::Randomize => "randomize",
        SeedMode::Fixed => "fixed",
    }
}

fn str_to_seed_mode(s: &str) -> SeedMode {
    match s {
        "fixed" => SeedMode::Fixed,
        _ => SeedMode::Randomize,
    }
}

fn saved_prompt_matches_query(item: &SavedPrompt, query: &str) -> bool {
    if item.title.to_lowercase().contains(query) {
        return true;
    }
    if item.memo_ja.to_lowercase().contains(query) {
        return true;
    }
    if item
        .tags
        .iter()
        .any(|t| t.to_lowercase().contains(query))
    {
        return true;
    }
    item.prompts.values().any(|v| v.to_lowercase().contains(query))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn settings_roundtrip() {
        let db = AppDb::open_in_memory().unwrap();

        // Empty DB -> default settings.
        let loaded = db.load_settings().unwrap();
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(AppSettings::default()).unwrap()
        );

        // Save and reload preserves all fields.
        let mut settings = AppSettings::default();
        settings.llm_engine = LlmEngineKindForTest::from_kind();
        settings.custom_unload_url = "https://example.com/unload".to_string();
        settings.custom_unload_method = "PUT".to_string();
        settings.custom_unload_body = "{\"force\":true}".to_string();
        settings.custom_unload_command = "shutdown.cmd".to_string();
        settings.auto_unload_llm_before_comfy = false;
        settings.auto_free_comfy_before_llm = true;
        settings.show_reasoning_content = true;
        settings.comfy_output_dir_hint = "F:/Outputs".to_string();
        db.save_settings(&settings).unwrap();

        let reloaded = db.load_settings().unwrap();
        assert_eq!(reloaded.llm_engine, settings.llm_engine);
        assert_eq!(reloaded.custom_unload_url, settings.custom_unload_url);
        assert_eq!(reloaded.custom_unload_method, settings.custom_unload_method);
        assert_eq!(reloaded.custom_unload_body, settings.custom_unload_body);
        assert_eq!(reloaded.custom_unload_command, settings.custom_unload_command);
        assert_eq!(
            reloaded.auto_unload_llm_before_comfy,
            settings.auto_unload_llm_before_comfy
        );
        assert_eq!(
            reloaded.auto_free_comfy_before_llm,
            settings.auto_free_comfy_before_llm
        );
        assert_eq!(reloaded.show_reasoning_content, settings.show_reasoning_content);
        assert_eq!(
            reloaded.comfy_output_dir_hint,
            settings.comfy_output_dir_hint
        );
    }

    // Helper to obtain a distinctive LlmEngineKind value.
    struct LlmEngineKindForTest;
    impl LlmEngineKindForTest {
        fn from_kind() -> crate::models::LlmEngineKind {
            crate::models::LlmEngineKind::CustomCommand
        }
    }

    #[test]
    fn workflow_get_or_create_and_update() {
        let db = AppDb::open_in_memory().unwrap();

        // Idempotent creation.
        let first = db.get_or_create_workflow("workflows/wan_i2v.json").unwrap();
        assert_eq!(first.display_name, "wan_i2v");
        assert_eq!(first.system_prompt, WorkflowRecord::default_system_prompt());
        assert!(!first.send_image_to_llm);
        assert_eq!(first.seed_mode, SeedMode::Randomize);
        assert_eq!(first.fixed_seed, 0);
        assert!(first.target_prompt_nodes.is_empty());

        let second = db.get_or_create_workflow("workflows/wan_i2v.json").unwrap();
        assert_eq!(second.id, first.id);

        // Update all editable columns.
        let mut record = first.clone();
        record.display_name = "My Wan i2v".to_string();
        record.system_prompt = "custom system prompt".to_string();
        record.target_image_node_id = Some("42".to_string());
        record.target_prompt_nodes = vec![TargetPromptNode {
            node_id: "6".to_string(),
            field_name: "text".to_string(),
            label: "Prompt".to_string(),
            role: crate::models::PromptSlotRole::Positive,
        }];
        record.fallback_api_json = Some("{\"6\":{\"text\":\"x\"}}".to_string());
        record.send_image_to_llm = true;
        record.seed_mode = SeedMode::Fixed;
        record.fixed_seed = 12345;
        db.update_workflow(&record).unwrap();

        let loaded = db.get_workflow_by_path("workflows/wan_i2v.json").unwrap();
        let loaded = loaded.expect("workflow should exist");
        assert_eq!(loaded.display_name, "My Wan i2v");
        assert_eq!(loaded.system_prompt, "custom system prompt");
        assert_eq!(loaded.target_image_node_id.as_deref(), Some("42"));
        assert_eq!(loaded.target_prompt_nodes, record.target_prompt_nodes);
        assert_eq!(loaded.fallback_api_json.as_deref(), Some(record.fallback_api_json.as_deref().unwrap()));
        assert!(loaded.send_image_to_llm);
        assert_eq!(loaded.seed_mode, SeedMode::Fixed);
        assert_eq!(loaded.fixed_seed, 12345);

        // Missing path -> None
        assert!(db.get_workflow_by_path("nonexistent.json").unwrap().is_none());

        // list_workflows includes the record.
        let list = db.list_workflows().unwrap();
        assert!(list.iter().any(|w| w.id == loaded.id));
    }

    #[test]
    fn saved_prompts_workflow_isolation_and_search() {
        let db = AppDb::open_in_memory().unwrap();

        let wf_a = db.get_or_create_workflow("workflows/a.json").unwrap();
        let wf_b = db.get_or_create_workflow("workflows/b.json").unwrap();

        let mut prompts = BTreeMap::new();
        prompts.insert("6:text".to_string(), "a sunset over the mountains".to_string());
        let tags = vec!["landscape".to_string(), "GoldenHour".to_string()];
        let saved = db
            .save_prompt(
                wf_a.id,
                "Dusk Landscape",
                &prompts,
                "夕方の山並み",
                &tags,
                Some("out001.png"),
            )
            .unwrap();
        assert!(!saved.is_favorite);
        assert!(saved.last_output_filename.is_some());

        // Workflow isolation.
        assert!(db.list_saved_prompts(wf_a.id, "", false).unwrap().iter().any(|p| p.id == saved.id));
        assert!(db.list_saved_prompts(wf_b.id, "", false).unwrap().is_empty());

        // Search across title / memo / tags / prompt text, case-insensitive.
        assert_eq!(db.list_saved_prompts(wf_a.id, "dusk", false).unwrap().len(), 1);
        assert_eq!(db.list_saved_prompts(wf_a.id, "山並み", false).unwrap().len(), 1);
        assert_eq!(db.list_saved_prompts(wf_a.id, "GOLDENHOUR", false).unwrap().len(), 1);
        assert_eq!(db.list_saved_prompts(wf_a.id, "sunset", false).unwrap().len(), 1);
        assert_eq!(db.list_saved_prompts(wf_a.id, "no-match-xyz", false).unwrap().len(), 0);

        // Favorite toggle changes ordering and favorites_only works.
        let s2_prompts: BTreeMap<String, String> = BTreeMap::new();
        let second = db.save_prompt(wf_a.id, "Second", &s2_prompts, "", &[], None).unwrap();

        let before: Vec<i64> = db.list_saved_prompts(wf_a.id, "", false).unwrap().iter().map(|p| p.id).collect();
        let new_state = db.toggle_prompt_favorite(saved.id).unwrap();
        assert!(new_state, "toggle should set favorite");
        let after: Vec<i64> = db.list_saved_prompts(wf_a.id, "", false).unwrap().iter().map(|p| p.id).collect();
        assert_eq!(after.first(), Some(&saved.id));
        assert!(before.len() == after.len());

        let favorites = db.list_saved_prompts(wf_a.id, "", true).unwrap();
        assert_eq!(favorites.len(), 1);
        assert_eq!(favorites[0].id, saved.id);

        // Toggle back off and verify state.
        let off = db.toggle_prompt_favorite(saved.id).unwrap();
        assert!(!off);
        assert!(db.list_saved_prompts(wf_a.id, "", true).unwrap().is_empty());

        // Update works cleanly.
        let mut item = db.list_saved_prompts(wf_a.id, "", false).unwrap().into_iter().find(|p| p.id == second.id).unwrap();
        item.title = "Updated Title".to_string();
        item.memo_ja = "メモ更新".to_string();
        db.update_saved_prompt(&item).unwrap();
        let updated = db.list_saved_prompts(wf_a.id, "Updated", false).unwrap();
        assert_eq!(updated.len(), 1);
        assert!(updated[0].memo_ja.contains("メモ更新"));

        // Delete works cleanly.
        db.delete_saved_prompt(saved.id).unwrap();
        assert!(!db.list_saved_prompts(wf_a.id, "", false).unwrap().iter().any(|p| p.id == saved.id));
    }

    #[test]
    fn chat_messages_append_list_clear() {
        let db = AppDb::open_in_memory().unwrap();

        let wf_a = db.get_or_create_workflow("workflows/a.json").unwrap();
        let wf_b = db.get_or_create_workflow("workflows/b.json").unwrap();

        db.append_chat_message(wf_a.id, ChatRole::User, "Make a sunset image", "", false).unwrap();
        db.append_chat_message(
            wf_a.id,
            ChatRole::Assistant,
            "```prompt\na golden sunset over mountains\n```",
            "User wants a sunset scene.",
            true,
        )
        .unwrap();
        db.append_chat_message(wf_a.id, ChatRole::User, "Add fog", "", false).unwrap();

        let msgs = db.list_chat_messages(wf_a.id).unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].role, ChatRole::User);
        assert_eq!(msgs[1].role, ChatRole::Assistant);
        assert!(!msgs[1].reasoning_content.is_empty());
        assert!(msgs[1].included_image);
        assert!(msgs.iter().map(|m| m.id).is_sorted());

        // Workflow isolation.
        assert!(db.list_chat_messages(wf_b.id).unwrap().is_empty());

        // Clear.
        db.clear_chat_messages(wf_a.id).unwrap();
        assert!(db.list_chat_messages(wf_a.id).unwrap().is_empty());
    }

    #[test]
    fn file_backed_db_open() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("nested").join("sub").join("test.db");

        let db = AppDb::open(&db_path).unwrap();
        assert!(db_path.exists());

        let record = db.get_or_create_workflow("workflows/demo.json").unwrap();
        assert_eq!(record.display_name, "demo");
        db.update_workflow(&record).unwrap();

        let reloaded = AppDb::open(&db_path).unwrap();
        let fetched = reloaded.get_workflow_by_path("workflows/demo.json").unwrap();
        assert!(fetched.is_some());
        assert_eq!(fetched.unwrap().display_name, "demo");

        // Re-opening an existing DB is safe and idempotent.
        drop(reloaded);
        let reopened = AppDb::open(&db_path).unwrap();
        assert!(reopened.list_workflows().unwrap().len() >= 1);
    }

    #[test]
    fn workflow_favorite_toggle_and_list() {
        let db = AppDb::open_in_memory().unwrap();
        let a = db.get_or_create_workflow("a.json").unwrap();
        let b = db.get_or_create_workflow("b.json").unwrap();
        assert!(!a.is_favorite);
        assert!(!b.is_favorite);

        assert!(db.toggle_workflow_favorite("b.json").unwrap());
        let favs = db.list_favorite_workflow_paths().unwrap();
        assert!(favs.contains("b.json"));
        assert!(!favs.contains("a.json"));

        let listed = db.list_workflows().unwrap();
        assert_eq!(listed[0].comfy_path, "b.json");
        assert!(listed[0].is_favorite);

        assert!(!db.toggle_workflow_favorite("b.json").unwrap());
        assert!(db.list_favorite_workflow_paths().unwrap().is_empty());
    }

    #[test]
    fn migrate_legacy_db_copies_existing_data_once() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy").join("comfyui_prompt_studio.db");
        let new_path = dir.path().join("biscui").join("biscui.db");

        {
            let db = AppDb::open(&legacy).unwrap();
            db.get_or_create_workflow("workflows/hero.json").unwrap();
            db.toggle_workflow_favorite("workflows/hero.json").unwrap();
        }

        assert!(migrate_legacy_db_if_needed(&legacy, &new_path));
        assert!(new_path.is_file());
        assert!(legacy.is_file(), "legacy backup must remain untouched");

        let migrated = AppDb::open(&new_path).unwrap();
        let favs = migrated.list_favorite_workflow_paths().unwrap();
        assert!(favs.contains("workflows/hero.json"));

        // Second call is a no-op because destination already exists.
        assert!(!migrate_legacy_db_if_needed(&legacy, &new_path));
    }
}