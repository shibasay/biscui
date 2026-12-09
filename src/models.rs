use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Supported local LLM server unload profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmEngineKind {
    /// Strata local server: POST {origin}/unload?wait=1 (fallback /v1/unload?wait=1)
    Strata,
    /// Ollama: POST {origin}/api/generate with {"model": ..., "keep_alive": 0}
    Ollama,
    /// LM Studio: POST {origin}/api/v1/models/unload
    LmStudio,
    /// llama.cpp llama-server router mode: POST {origin}/models/unload
    LlamaServer,
    /// Custom HTTP request
    CustomHttp,
    /// Custom shell command
    CustomCommand,
}

impl Default for LlmEngineKind {
    fn default() -> Self {
        Self::Strata
    }
}

impl LlmEngineKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Strata => "Strata (デフォルト)",
            Self::Ollama => "Ollama",
            Self::LmStudio => "LM Studio",
            Self::LlamaServer => "llama-server (llama.cpp)",
            Self::CustomHttp => "カスタム HTTP",
            Self::CustomCommand => "カスタムコマンド",
        }
    }

    pub const ALL: &'static [LlmEngineKind] = &[
        LlmEngineKind::Strata,
        LlmEngineKind::Ollama,
        LlmEngineKind::LmStudio,
        LlmEngineKind::LlamaServer,
        LlmEngineKind::CustomHttp,
        LlmEngineKind::CustomCommand,
    ];
}

/// Application-wide settings persisted in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub comfy_base_url: String,
    pub llm_base_url: String,
    pub llm_api_key: String,
    pub llm_model: String,
    pub llm_engine: LlmEngineKind,
    pub custom_unload_url: String,
    pub custom_unload_method: String,
    pub custom_unload_body: String,
    pub custom_unload_command: String,
    pub auto_unload_llm_before_comfy: bool,
    pub auto_free_comfy_before_llm: bool,
    pub show_reasoning_content: bool,
    #[serde(default)]
    pub comfy_input_dir_hint: String,
    #[serde(default)]
    pub comfy_output_dir_hint: String,
    /// Shared height (px) for left-pane reference image preview frames (`None` = auto default).
    #[serde(default)]
    pub ref_preview_height: Option<f32>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            comfy_base_url: "http://127.0.0.1:8188".to_string(),
            llm_base_url: "http://127.0.0.1:8081/v1".to_string(),
            llm_api_key: "strata-local".to_string(),
            llm_model: String::new(),
            llm_engine: LlmEngineKind::Strata,
            custom_unload_url: "http://127.0.0.1:8081/unload?wait=1".to_string(),
            custom_unload_method: "POST".to_string(),
            custom_unload_body: "{}".to_string(),
            custom_unload_command: String::new(),
            auto_unload_llm_before_comfy: true,
            auto_free_comfy_before_llm: false,
            show_reasoning_content: false,
            comfy_input_dir_hint: String::new(),
            comfy_output_dir_hint: String::new(),
            ref_preview_height: None,
        }
    }
}

/// Seed control strategy when submitting a ComfyUI prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedMode {
    Randomize,
    Fixed,
}

impl Default for SeedMode {
    fn default() -> Self {
        Self::Randomize
    }
}

/// Role of a selected prompt input node in a workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSlotRole {
    Positive,
    Negative,
    Other,
}

impl Default for PromptSlotRole {
    fn default() -> Self {
        Self::Positive
    }
}

impl PromptSlotRole {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Positive => "Positive",
            Self::Negative => "Negative",
            Self::Other => "Other",
        }
    }
}

/// Mapping from a workflow node to an editable prompt slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetPromptNode {
    pub node_id: String,
    pub field_name: String,
    pub label: String,
    pub role: PromptSlotRole,
}

/// Per-workflow configuration persisted in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRecord {
    pub id: i64,
    pub comfy_path: String,
    pub display_name: String,
    pub system_prompt: String,
    pub target_image_node_id: Option<String>,
    pub target_prompt_nodes: Vec<TargetPromptNode>,
    pub fallback_api_json: Option<String>,
    pub send_image_to_llm: bool,
    pub seed_mode: SeedMode,
    pub fixed_seed: u64,
    pub is_favorite: bool,
    pub updated_at: String,
}

impl WorkflowRecord {
    pub fn default_system_prompt() -> String {
        concat!(
            "あなたは ComfyUI で動作する画像・動画生成モデル向けの英語プロンプト作成アシスタントです。\n",
            "ユーザーの日本語のアイデアや修正指示をもとに、ComfyUI 側モデルの作法に沿った自然で高品質な英語プロンプトを提案してください。\n\n",
            "出力ルール:\n",
            "- 簡潔な日本語の解説を添えつつ、ComfyUI にそのまま入力できる英語プロンプトを必ず以下のコードブロック形式で出力してください。\n",
            "```prompt\n",
            "<Positive English prompt here>\n",
            "```\n",
            "- ネガティブプロンプトが必要な場合は以下も出力してください。\n",
            "```negative\n",
            "<Negative English prompt here>\n",
            "```\n"
        )
        .to_string()
    }
}

/// A saved prompt entry belonging to a specific workflow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPrompt {
    pub id: i64,
    pub workflow_id: i64,
    pub title: String,
    /// Map of "{node_id}:{field_name}" (or "{node_id}") -> prompt text
    pub prompts: BTreeMap<String, String>,
    pub memo_ja: String,
    pub tags: Vec<String>,
    pub is_favorite: bool,
    pub last_output_filename: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Chat role in LLM conversation history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
}

impl ChatRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "assistant" => Self::Assistant,
            _ => Self::User,
        }
    }
}

/// A single persisted LLM chat message for a workflow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    pub workflow_id: i64,
    pub role: ChatRole,
    pub content: String,
    pub reasoning_content: String,
    pub included_image: bool,
    pub created_at: String,
}

/// System prompt preset templates for common ComfyUI model families.
#[derive(Debug, Clone, Copy)]
pub struct SystemPromptPreset {
    pub name: &'static str,
    pub prompt: &'static str,
}

pub const SYSTEM_PROMPT_PRESETS: &[SystemPromptPreset] = &[
    SystemPromptPreset {
        name: "汎用（自然文英語）",
        prompt: concat!(
            "あなたは ComfyUI の生成モデル向け英語プロンプト設計アシスタントです。\n",
            "ユーザーの日本語の要望を、被写体・動作・構図・照明・質感・雰囲気を含む明確な英語プロンプトに変換してください。\n",
            "必ず ```prompt ... ``` ブロックに英語プロンプトを記述し、必要に応じて ```negative ... ``` ブロックも出してください。"
        ),
    },
    SystemPromptPreset {
        name: "Flux / Qwen-Image 系（詳細自然文・Negative不要）",
        prompt: concat!(
            "あなたは Flux / Qwen-Image 系の自然言語ベース画像生成モデル向けプロンプト専門家です。\n",
            "タグの羅列や重み構文 (word:1.2) は避け、カメラアングル・被写体・服装・表情・背景・光の当たり方・色彩を自然な英語の文章で具体的に記述してください。\n",
            "必ず ```prompt ... ``` ブロックに英語プロンプトのみを記述してください。"
        ),
    },
    SystemPromptPreset {
        name: "SDXL / Illustrious / Pony 系（タグ形式＋Negative）",
        prompt: concat!(
            "あなたは SDXL / Illustrious / Pony 系アニメ・イラストモデルのプロンプト専門家です。\n",
            "Danbooru 風の簡潔な英語タグをカンマ区切りで優先度順に並べて出力してください。\n",
            "必ず ```prompt ... ``` にポジティブタグ、```negative ... ``` にネガティブタグを出力してください。"
        ),
    },
    SystemPromptPreset {
        name: "Wan / Hunyuan / 動画生成 i2v 系（動き・カメラワーク重視）",
        prompt: concat!(
            "あなたは Image-to-Video (Wan / HunyuanVideo 等) モデル向けの英語プロンプト専門家です。\n",
            "参照画像がある場合は元の構図・人物特徴を維持しつつ、時間経過に伴う動き（髪や衣服の揺れ、表情変化、背景の動き）、カメラワーク（slow push-in, gentle pan 等）、物理的な自然さを英語の自然文で簡潔かつ具体的に記述してください。\n",
            "必ず ```prompt ... ``` ブロックに英語プロンプトを出力し、必要に応じて ```negative ... ``` も添えてください。"
        ),
    },
    SystemPromptPreset {
        name: "MiniMax H3 Video (T2VA/I2VA/Ref2VA・3セクション公式形式)",
        prompt: concat!(
            "あなたは ComfyUI 上で動作する MiniMax H3 動画生成モデル（T2VA / I2VA / FL2VA / Ref2VA）専用の英語プロンプト専門家です。\n",
            "ユーザーの日本語アイデアや修正指示を、MiniMax H3 公式仕様の厳密な 3 セクション構造の英語プロンプトへ変換してください。\n\n",
            "MiniMax H3 公式フォーマット規則:\n",
            "1. `integrated_multimodal_description:` — 時系列に沿って `[Shot 1]`, `[Shot 2]` のようにショット単位で、被写体・動作・表情変化・カメラワーク（slow dolly-in, pan, tracking shot 等）・照明・セリフ（ある場合の話者と発話内容）を自然な英語で具体的に記述する。参照画像（I2VA/Ref2VA）がある場合は、元画像の人物特徴・服装・背景の一貫性を保ちつつ動きを展開する。\n",
            "2. `overall_soundscape:` — 環境音・物理的な効果音（足音、風の音、衣擦れ、雨音、環境アンビエンス等）を英語 1〜4 文で要約する（セリフやBGMはここに書かない）。無音なら `N/A`。\n",
            "3. `non_diegetic_music:` — 視聴者にのみ聞こえる BGM（楽器編成・テンポ・ムード）を英語 1〜3 文で記述する。BGM 不要なら `N/A`。\n\n",
            "出力ルール:\n",
            "- 簡潔な日本語の補足説明の後、そのまま ComfyUI に入力できる完全な 3 セクション英語プロンプトを必ず以下の形式で出力してください。\n",
            "```prompt\n",
            "integrated_multimodal_description: [Shot 1] ...\n",
            "overall_soundscape: ...\n",
            "non_diegetic_music: ...\n",
            "```"
        ),
    },
    SystemPromptPreset {
        name: "MiniMax H3 Image（高解像度自然文・画像編集対応）",
        prompt: concat!(
            "あなたは ComfyUI 上で動作する MiniMax-H3-Image（高解像度画像生成・画像編集）モデル向けの英語プロンプト専門家です。\n",
            "タグ羅列や重み構文は使わず、構図・被写体・ポーズ・表情・服装・背景・ライティング・質感・スタイルを明瞭な英語の自然文で記述してください。\n",
            "参照画像を編集する場合は「何を維持し、何を変更するか」を具体的に英語で指示してください。\n",
            "必ず ```prompt ... ``` ブロックに英語プロンプトのみを記述してください。"
        ),
    },
];
