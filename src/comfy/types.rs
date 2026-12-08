//! Shared ComfyUI data types used by the HTTP/WebSocket client and converter.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Entry returned from ComfyUI `/userdata` or `/v2/userdata` listings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowFileEntry {
    pub path: String,
    pub size: Option<u64>,
    pub modified: Option<f64>,
}

/// Wrapper handling plain-string paths, `/userdata` full_info objects, and
/// `/v2/userdata` structured file/directory entries.
#[derive(Debug, Clone)]
pub enum UserDataEntry {
    Path(String),
    Entry(WorkflowFileEntry),
    Directory(String),
}

impl UserDataEntry {
    /// Parse one raw JSON value from a `/userdata` or `/v2/userdata` listing.
    pub fn parse(value: &Value) -> Option<Self> {
        if let Some(s) = value.as_str() {
            return Some(Self::Path(s.to_string()));
        }
        if let Some(obj) = value.as_object() {
            let entry_type = obj.get("type").and_then(Value::as_str);
            let raw_path = obj
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let raw_name = obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            // In `/v2/userdata`, `path` may be the parent folder or full relative path while `name` is the item name.
            let combined = match (raw_path, raw_name) {
                (Some(p), Some(n)) => {
                    let p_norm = p.replace('\\', "/");
                    let p_trim = p_norm.trim_end_matches('/');
                    if p_trim == n || p_trim.ends_with(&format!("/{}", n)) {
                        p_trim.to_string()
                    } else if p_trim.is_empty() {
                        n.to_string()
                    } else {
                        format!("{}/{}", p_trim, n)
                    }
                }
                (Some(p), None) => p.replace('\\', "/"),
                (None, Some(n)) => n.replace('\\', "/"),
                (None, None) => return None,
            };

            if entry_type == Some("directory") {
                return Some(Self::Directory(combined));
            }
            let size = obj.get("size").and_then(Value::as_u64);
            let modified = obj.get("modified").and_then(Value::as_f64);
            return Some(Self::Entry(WorkflowFileEntry {
                path: combined,
                size,
                modified,
            }));
        }
        None
    }

    /// The workflow/file path regardless of wire format.
    pub fn path(&self) -> &str {
        match self {
            Self::Path(p) => p,
            Self::Entry(e) => &e.path,
            Self::Directory(d) => d,
        }
    }
}

/// Parse a `/userdata` listing (array of entries) tolerating both wire shapes.
pub fn parse_userdata_entries(value: &Value) -> Vec<UserDataEntry> {
    match value {
        Value::Array(arr) => arr.iter().filter_map(UserDataEntry::parse).collect(),
        Value::Null => Vec::new(),
        _ => Vec::new(),
    }
}

/// Ordered input names as provided by `/object_info`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputOrder {
    #[serde(default)]
    pub required: Option<Vec<String>>,
    #[serde(default)]
    pub optional: Option<Vec<String>>,
}

/// Node definition as returned by ComfyUI `/object_info`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeObjectInfo {
    #[serde(default)]
    pub input: Option<Map<String, Value>>,
    #[serde(default)]
    pub input_order: Option<InputOrder>,
    #[serde(default)]
    pub output: Option<Vec<Value>>,
    #[serde(default)]
    pub output_name: Option<Vec<String>>,
    #[serde(default)]
    pub display_name: Option<String>,
}

use serde_json::Map;

/// Parsed `/object_info` payload.
pub type ObjectInfoMap = HashMap<String, NodeObjectInfo>;

/// Reference to a downstream node input connected from a node's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeConnectionRef {
    pub target_node_id: String,
    pub target_title: String,
    pub target_input_name: String,
}

/// Summary of an active node in a workflow (sorted roughly upstream -> downstream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowNodeSummary {
    pub node_id: String,
    pub class_type: String,
    pub title: String,
    pub is_image_node: bool,
    pub is_prompt_node: bool,
    pub upstream_node_ids: Vec<String>,
    pub downstream: Vec<NodeConnectionRef>,
}

/// An image-input node discovered in a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredImageNode {
    pub node_id: String,
    pub class_type: String,
    pub title: String,
    pub field_name: String,
    /// Filename or full local file path (e.g. `"hero.png"`, `"sub/hero.png"`, or `"F:\\imgs\\hero.png"`).
    pub current_filename: String,
    /// ComfyUI folder type when relative (`"input"`, `"output"`, `"temp"`).
    pub folder_type: String,
    /// Available file choices reported by `/object_info` for this node's image widget.
    pub available_files: Vec<String>,
    /// Downstream nodes & input slot names this image node connects into (e.g. `image1`, `image2`).
    pub downstream_connections: Vec<NodeConnectionRef>,
}

/// A text/prompt-input node discovered in a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPromptNode {
    pub node_id: String,
    pub class_type: String,
    pub title: String,
    pub field_name: String,
    pub current_text: String,
    pub suggested_role: crate::models::PromptSlotRole,
    pub downstream_connections: Vec<NodeConnectionRef>,
}

/// A seed-bearing node discovered in a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSeedNode {
    pub node_id: String,
    pub class_type: String,
    pub title: String,
    pub field_name: String,
    pub current_seed: u64,
}

/// Summary of a parsed workflow (accepts both UI and API format JSON).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInspection {
    pub is_api_format: bool,
    pub image_nodes: Vec<DiscoveredImageNode>,
    pub prompt_nodes: Vec<DiscoveredPromptNode>,
    pub seed_nodes: Vec<DiscoveredSeedNode>,
    pub node_summaries: Vec<WorkflowNodeSummary>,
    pub warnings: Vec<String>,
}

/// One output media item from ComfyUI `/history` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputMediaRef {
    pub node_id: String,
    pub filename: String,
    pub subfolder: String,
    pub folder_type: String,
    pub format: Option<String>,
    pub is_video: bool,
}

/// Parsed WebSocket events from ComfyUI.
#[derive(Debug, Clone)]
pub enum ComfyWsEvent {
    Status { queue_remaining: usize },
    ExecutionStart { prompt_id: String },
    Executing { prompt_id: String, node: Option<String> },
    Progress {
        prompt_id: Option<String>,
        node: Option<String>,
        value: u64,
        max: u64,
    },
    Executed {
        prompt_id: String,
        node: String,
        outputs: Vec<OutputMediaRef>,
    },
    ExecutionError {
        prompt_id: String,
        node_id: Option<String>,
        node_type: Option<String>,
        exception_message: String,
    },
    ExecutionInterrupted { prompt_id: Option<String> },
    BinaryPreview { bytes: Vec<u8> },
}

/// Response from ComfyUI `/prompt` submission.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptSubmitResponse {
    pub prompt_id: String,
    #[serde(default)]
    pub number: Option<u64>,
    #[serde(default)]
    pub node_errors: Option<Value>,
}

/// Detect a video media item from its filename or declared format.
fn is_video_media(filename: &str, format: Option<&String>) -> bool {
    let lower = filename.to_lowercase();
    let ext_is_video = [".mp4", ".webm", ".mov", ".mkv", ".avi"]
        .iter()
        .any(|ext| lower.ends_with(ext));
    if ext_is_video {
        return true;
    }
    format.map(|f| f.starts_with("video/")).unwrap_or(false)
}

/// Extract media references from a ComfyUI `/history` outputs object
/// (`{"<node_id>": {"images": [...], "gifs": [...], "videos": [...]}}`).
pub fn extract_outputs_from_history_outputs(outputs_obj: &Value) -> Vec<OutputMediaRef> {
    let mut refs = Vec::new();
    let Some(obj) = outputs_obj.as_object() else {
        return refs;
    };
    for (node_id, val) in obj {
        let Some(node_obj) = val.as_object() else {
            continue;
        };
        for key in ["images", "gifs", "videos"] {
            let Some(items) = node_obj.get(key).and_then(Value::as_array) else {
                continue;
            };
            for item in items {
                let (filename, subfolder, folder_type, format) = match item {
                    Value::String(s) => (s.clone(), String::new(), "output".into(), None),
                    Value::Object(o) => (
                        o.get("filename")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        o.get("subfolder")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        o.get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("output")
                            .to_string(),
                        o.get("format").and_then(Value::as_str).map(String::from),
                    ),
                    _ => continue,
                };
                let is_video = is_video_media(&filename, format.as_ref());
                refs.push(OutputMediaRef {
                    node_id: node_id.clone(),
                    filename,
                    subfolder,
                    folder_type,
                    format,
                    is_video,
                });
            }
        }
    }
    refs
}