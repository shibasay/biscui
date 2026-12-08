//! ComfyUI UI JSON -> API JSON conversion, workflow inspection, prompt /
//! seed injection.
//!
//! Privacy rule: all tests use synthetic workflow JSON fixtures inline.

use crate::comfy::types::{
    DiscoveredImageNode, DiscoveredPromptNode, DiscoveredSeedNode, NodeConnectionRef,
    ObjectInfoMap, WorkflowInspection, WorkflowNodeSummary,
};
use crate::models::{PromptSlotRole, SeedMode};
use anyhow::Result;
use rand::Rng;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Strings used by LiteGraph for `control_after_generate`.
const CONTROL_STRINGS: &[&str] = &["fixed", "increment", "decrement", "randomize"];

/// Recognized text/prompt node classes.
const TEXT_LIKE_CLASSES: &[&str] = &[
    "CLIPTextEncode",
    "CLIPTextEncodeFlux",
    "CLIPTextEncodeSDXL",
    "CLIPTextEncodeQwenImageEdit",
    "WanTextEncode",
    "PrimitiveString",
    "PrimitiveStringMultiline",
    "String",
    "StringLiteral",
    "ShowText",
    "Text Multiline",
];

/// Fields excluded from prompt-node discovery.
const PROMPT_EXCLUDE_FIELDS: &[&str] = &[
    "filename_prefix",
    "image",
    "ckpt_name",
    "lora_name",
    "vae_name",
    "unet_name",
    "clip_name",
    "control_net_name",
];

/// Nodes that exist only in LiteGraph (frontend-only virtual widgets) and must
/// never appear in ComfyUI backend API `/prompt` payloads.
const FRONTEND_ONLY_CLASSES: &[&str] = &[
    "PrimitiveNode",
    "Reroute",
    "Note",
    "MarkdownNote",
    "Fast Groups Bypasser (rgthree)",
    "Fast Groups Muter (rgthree)",
    "Fast Bypasser (rgthree)",
    "Fast Muter (rgthree)",
    "Fast Actions Button (rgthree)",
    "Bookmark (rgthree)",
    "Label (rgthree)",
];

/// Returns true if `workflow` is already a ComfyUI API-format prompt map.
pub fn is_api_format_json(workflow: &Value) -> bool {
    if let Some(nodes) = workflow.get("nodes") {
        if nodes.is_array() {
            return false;
        }
    }
    let Some(obj) = workflow.as_object() else {
        return false;
    };
    !obj.is_empty()
        && obj.values().all(|v| {
            v.get("class_type").is_some() && v.get("inputs").is_some()
        })
}

// ---------------------------------------------------------------------------
// Inspection
// ---------------------------------------------------------------------------

fn node_title(class_type: &str, title_value: Option<&Value>) -> String {
    title_value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(class_type)
        .to_string()
}

/// Suggest a prompt-slot role from the node title and connected input names.
fn infer_prompt_role(title: &str, connected_input_names: &[String]) -> PromptSlotRole {
    let mut hay = String::from(title);
    hay.push('\n');
    hay.push_str(&connected_input_names.join("\n"));
    let hay = hay.to_lowercase();
    if hay.contains("neg") || hay.contains("negative") || hay.contains("ネガ") {
        PromptSlotRole::Negative
    } else if hay.contains("pos") || hay.contains("positive") || hay.contains("ポジ") {
        PromptSlotRole::Positive
    } else {
        PromptSlotRole::Other
    }
}

fn widgets_values_of(node: &Value) -> Vec<Value> {
    match node.get("widgets_values") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::Object(o)) => o.values().cloned().collect(),
        _ => Vec::new(),
    }
}

fn input_names_of(node: &Value) -> Vec<String> {
    node.get("inputs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|i| i.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn looks_like_text_class(class_type: &str) -> bool {
    TEXT_LIKE_CLASSES.contains(&class_type)
}

const IMAGE_PATH_FIELD_CANDIDATES: &[&str] = &[
    "image",
    "image_path",
    "filepath",
    "file_path",
    "path",
    "filename",
    "file",
    "img_path",
    "image_file",
    "url_or_path",
];

const IMAGE_DIR_FIELD_CANDIDATES: &[&str] = &["directory", "folder", "dir"];

const IMAGE_RESERVED_TOKENS: &[&str] = &[
    "input",
    "output",
    "temp",
    "image",
    "none",
    "null",
    "true",
    "false",
    "fixed",
    "increment",
    "decrement",
    "randomize",
    "single_image",
    "incremental_image",
];

const IMAGE_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".tif", ".tiff",
];

fn is_reserved_image_token(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || IMAGE_RESERVED_TOKENS.iter().any(|r| r.eq_ignore_ascii_case(t))
}

fn strip_comfy_folder_suffix(raw: &str) -> (String, Option<&'static str>) {
    let trimmed = raw.trim();
    for (suffix, ftype) in [
        (" [input]", "input"),
        (" [output]", "output"),
        (" [temp]", "temp"),
    ] {
        if let Some(stripped) = trimmed.strip_suffix(suffix) {
            return (stripped.trim().to_string(), Some(ftype));
        }
    }
    (trimmed.to_string(), None)
}

fn looks_like_image_filename(s: &str) -> bool {
    let (clean, _) = strip_comfy_folder_suffix(s);
    let lower = clean.to_lowercase();
    IMAGE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

fn is_absolute_local_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || s.starts_with("\\\\")
        || s.starts_with('/')
}

fn find_image_upload_fields(object_info: Option<&ObjectInfoMap>, class_type: &str) -> Vec<String> {
    let Some(oi) = object_info else {
        return Vec::new();
    };
    let Some(info) = oi.get(class_type) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, spec_opt) in collect_ordered_input_specs(info) {
        let is_img = spec_opt
            .as_ref()
            .and_then(Value::as_array)
            .and_then(|a| a.get(1))
            .and_then(Value::as_object)
            .and_then(|cfg| cfg.get("image_upload"))
            .and_then(Value::as_bool)
            == Some(true);
        if is_img {
            out.push(key);
        }
    }
    out
}

fn is_image_input_class(class_type: &str, object_info: Option<&ObjectInfoMap>) -> bool {
    let lower = class_type.to_lowercase();
    if lower.contains("save") || lower.contains("preview") {
        return false;
    }
    if lower.contains("loadimage")
        || lower.contains("imageload")
        || lower.contains("load_image")
        || lower.contains("load image")
    {
        return true;
    }
    !find_image_upload_fields(object_info, class_type).is_empty()
}

/// Resolve a string value from an API inputs map, following `[upstream_node_id, slot]`
/// links recursively through string/primitive nodes.
fn resolve_api_string_value(
    api_map: Option<&Map<String, Value>>,
    val: &Value,
    depth: usize,
) -> Option<String> {
    if depth > 8 {
        return None;
    }
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    let arr = val.as_array()?;
    let upstream_id = arr.first()?.as_str().map(String::from).or_else(|| {
        arr.first().and_then(Value::as_u64).map(|n| n.to_string())
    })?;
    let upstream_inputs = api_map?
        .get(&upstream_id)?
        .get("inputs")?
        .as_object()?;
    for key in ["value", "text", "string", "path", "filepath", "file_path", "image", "image_path"] {
        if let Some(v) = upstream_inputs.get(key) {
            if let Some(s) = resolve_api_string_value(api_map, v, depth + 1) {
                if !s.trim().is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// Extract `(field_name, filename_or_path, folder_type)` for an image loader node.
fn resolve_image_reference(
    mapped_inputs: &Map<String, Value>,
    raw_widgets: &[Value],
    api_map: Option<&Map<String, Value>>,
    object_info: Option<&ObjectInfoMap>,
    class_type: &str,
) -> (String, String, String) {
    let mut folder_type = "input".to_string();

    // Detect folder_type if explicitly provided (e.g., "input", "output", "temp").
    for key in ["type", "folder_type", "source", "directory_type"] {
        if let Some(v) = mapped_inputs.get(key).and_then(Value::as_str) {
            let lower = v.trim().to_lowercase();
            if matches!(lower.as_str(), "input" | "output" | "temp") {
                folder_type = lower;
                break;
            }
        }
    }
    if folder_type == "input" {
        for w in raw_widgets {
            if let Some(s) = w.as_str() {
                let lower = s.trim().to_lowercase();
                if matches!(lower.as_str(), "output" | "temp") {
                    folder_type = lower;
                    break;
                }
            }
        }
    }

    // Optional directory/subfolder prefix in the same node.
    // Ignore UI-filter sentinel values such as "(all)", "(root)", or ".".
    let mut dir_prefix: Option<String> = None;
    for key in IMAGE_DIR_FIELD_CANDIDATES {
        if let Some(val) = mapped_inputs.get(*key) {
            if let Some(s) = resolve_api_string_value(api_map, val, 0) {
                let trimmed = s.trim();
                let lower = trimmed.to_ascii_lowercase();
                if matches!(lower.as_str(), "input" | "output" | "temp") {
                    folder_type = lower;
                } else if !trimmed.is_empty()
                    && !matches!(
                        lower.as_str(),
                        "(all)" | "(root)" | "all" | "root" | "." | "./" | "none"
                    )
                {
                    dir_prefix = Some(trimmed.to_string());
                    break;
                }
            }
        }
    }

    // 1) Try object_info image_upload fields, then known path/image field names.
    let mut field_candidates = find_image_upload_fields(object_info, class_type);
    for &c in IMAGE_PATH_FIELD_CANDIDATES {
        if !field_candidates.iter().any(|x| x == c) {
            field_candidates.push(c.to_string());
        }
    }

    let mut chosen_field: Option<String> = None;
    let mut chosen_path: Option<String> = None;

    for field in &field_candidates {
        if let Some(val) = mapped_inputs.get(field) {
            if let Some(s) = resolve_api_string_value(api_map, val, 0) {
                if !is_reserved_image_token(&s) {
                    chosen_field = Some(field.clone());
                    chosen_path = Some(s);
                    break;
                }
            }
        }
    }

    // 2) Fallback: scan any remaining string value in mapped_inputs that looks like an image/path.
    if chosen_path.is_none() {
        for (k, v) in mapped_inputs {
            if IMAGE_DIR_FIELD_CANDIDATES.contains(&k.as_str()) {
                continue;
            }
            if let Some(s) = resolve_api_string_value(api_map, v, 0) {
                if !is_reserved_image_token(&s)
                    && (looks_like_image_filename(&s) || s.contains('\\') || s.contains('/'))
                {
                    chosen_field = Some(k.clone());
                    chosen_path = Some(s);
                    break;
                }
            }
        }
    }

    // 3) Fallback: scan raw_widgets array, skipping reserved tokens like "input" / "image".
    if chosen_path.is_none() {
        let mut path_like: Option<String> = None;
        let mut any_non_reserved: Option<String> = None;
        for w in raw_widgets {
            let Some(s) = w.as_str() else {
                continue;
            };
            if is_reserved_image_token(s) {
                continue;
            }
            if looks_like_image_filename(s) {
                chosen_path = Some(s.to_string());
                break;
            }
            if path_like.is_none() && (s.contains('\\') || s.contains('/')) {
                path_like = Some(s.to_string());
            }
            if any_non_reserved.is_none() {
                any_non_reserved = Some(s.to_string());
            }
        }
        if chosen_path.is_none() {
            chosen_path = path_like.or(any_non_reserved);
        }
    }

    let raw_selected = chosen_path.unwrap_or_default();
    let (mut clean_path, suffix_ftype) = strip_comfy_folder_suffix(&raw_selected);
    if let Some(ft) = suffix_ftype {
        folder_type = ft.to_string();
    }

    if let Some(dir) = dir_prefix {
        if !clean_path.is_empty() && !is_absolute_local_path(&clean_path) {
            let sep = if dir.contains('\\') { "\\" } else { "/" };
            clean_path = format!(
                "{}{}{}",
                dir.trim_end_matches(['/', '\\']),
                sep,
                clean_path.trim_start_matches(['/', '\\'])
            );
        }
    }

    let field_name = chosen_field.unwrap_or_else(|| "image".to_string());
    (field_name, clean_path, folder_type)
}

/// Extract dropdown choices for a combo widget field from `/object_info`
/// (supports both legacy V1 `[["a.png", ...], {...}]` and V3 `["COMBO", {"options": [...]}]`).
pub fn extract_combo_options(
    object_info: Option<&ObjectInfoMap>,
    class_type: &str,
    field_name: &str,
) -> Vec<String> {
    let Some(oi) = object_info else {
        return Vec::new();
    };
    let Some(info) = oi.get(class_type) else {
        return Vec::new();
    };
    let Some(spec) = lookup_input_spec(info, field_name) else {
        return Vec::new();
    };
    let Some(arr) = spec.as_array() else {
        return Vec::new();
    };
    if let Some(choices) = arr.first().and_then(Value::as_array) {
        return choices
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    if arr.first().and_then(Value::as_str) == Some("COMBO") {
        if let Some(opts) = arr
            .get(1)
            .and_then(|cfg| cfg.get("options"))
            .and_then(Value::as_array)
        {
            return opts
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
        }
    }
    Vec::new()
}

fn node_id_sort_key(id: &str) -> (u8, u64, String) {
    match id.parse::<u64>() {
        Ok(n) => (0, n, id.to_string()),
        Err(_) => (1, 0, id.to_string()),
    }
}

/// Build downstream connection maps (per source node) and a topologically ordered
/// list of active workflow nodes from an API-format node map.
fn build_connections_and_summaries(
    api_map: &Map<String, Value>,
    title_by_id: &HashMap<String, String>,
    image_ids: &HashSet<String>,
    prompt_ids: &HashSet<String>,
) -> (HashMap<String, Vec<NodeConnectionRef>>, Vec<WorkflowNodeSummary>) {
    let mut downstream_by_src: HashMap<String, Vec<NodeConnectionRef>> = HashMap::new();
    let mut upstream_by_dst: HashMap<String, Vec<String>> = HashMap::new();
    let mut in_degree: HashMap<String, usize> = HashMap::new();

    for id in api_map.keys() {
        in_degree.entry(id.clone()).or_insert(0);
    }

    for (target_id, node_val) in api_map {
        let target_class = node_val
            .get("class_type")
            .and_then(Value::as_str)
            .unwrap_or("Node");
        let target_title = title_by_id
            .get(target_id)
            .cloned()
            .unwrap_or_else(|| target_class.to_string());
        let Some(inputs) = node_val.get("inputs").and_then(Value::as_object) else {
            continue;
        };
        let mut seen_upstreams: HashSet<String> = HashSet::new();
        for (input_name, input_val) in inputs {
            let Some(arr) = input_val.as_array() else {
                continue;
            };
            if arr.len() < 2 {
                continue;
            }
            let Some(src_id) = arr[0]
                .as_str()
                .map(String::from)
                .or_else(|| arr[0].as_u64().map(|n| n.to_string()))
            else {
                continue;
            };
            if !api_map.contains_key(&src_id) {
                continue;
            }
            downstream_by_src
                .entry(src_id.clone())
                .or_default()
                .push(NodeConnectionRef {
                    target_node_id: target_id.clone(),
                    target_title: target_title.clone(),
                    target_input_name: input_name.clone(),
                });
            if seen_upstreams.insert(src_id.clone()) {
                upstream_by_dst
                    .entry(target_id.clone())
                    .or_default()
                    .push(src_id);
                *in_degree.entry(target_id.clone()).or_insert(0) += 1;
            }
        }
    }

    // Sort downstream edges deterministically by target node id then input name.
    for edges in downstream_by_src.values_mut() {
        edges.sort_by(|a, b| {
            node_id_sort_key(&a.target_node_id)
                .cmp(&node_id_sort_key(&b.target_node_id))
                .then_with(|| a.target_input_name.cmp(&b.target_input_name))
        });
    }
    for ups in upstream_by_dst.values_mut() {
        ups.sort_by(|a, b| node_id_sort_key(a).cmp(&node_id_sort_key(b)));
    }

    // Kahn's topological sort (upstream -> downstream), tie-broken by numeric node id.
    let mut ready: Vec<String> = in_degree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(id, _)| id.clone())
        .collect();
    ready.sort_by(|a, b| node_id_sort_key(a).cmp(&node_id_sort_key(b)));

    let mut ordered_ids: Vec<String> = Vec::with_capacity(api_map.len());
    let mut visited: HashSet<String> = HashSet::new();

    while !ready.is_empty() {
        let cur = ready.remove(0);
        if !visited.insert(cur.clone()) {
            continue;
        }
        ordered_ids.push(cur.clone());
        if let Some(edges) = downstream_by_src.get(&cur) {
            let mut next_targets: Vec<String> = edges
                .iter()
                .map(|e| e.target_node_id.clone())
                .collect();
            next_targets.sort();
            next_targets.dedup();
            for tgt in next_targets {
                if let Some(deg) = in_degree.get_mut(&tgt) {
                    if *deg > 0 {
                        *deg -= 1;
                    }
                    if *deg == 0 && !visited.contains(&tgt) {
                        ready.push(tgt);
                    }
                }
            }
            ready.sort_by(|a, b| node_id_sort_key(a).cmp(&node_id_sort_key(b)));
        }
    }

    // Append any remaining nodes (in case of cycles).
    let mut remaining: Vec<String> = api_map
        .keys()
        .filter(|id| !visited.contains(*id))
        .cloned()
        .collect();
    remaining.sort_by(|a, b| node_id_sort_key(a).cmp(&node_id_sort_key(b)));
    ordered_ids.extend(remaining);

    let summaries = ordered_ids
        .into_iter()
        .filter_map(|id| {
            let node_val = api_map.get(&id)?;
            let class_type = node_val
                .get("class_type")
                .and_then(Value::as_str)
                .unwrap_or("Node")
                .to_string();
            let title = title_by_id
                .get(&id)
                .cloned()
                .unwrap_or_else(|| class_type.clone());
            Some(WorkflowNodeSummary {
                is_image_node: image_ids.contains(&id),
                is_prompt_node: prompt_ids.contains(&id),
                upstream_node_ids: upstream_by_dst.get(&id).cloned().unwrap_or_default(),
                downstream: downstream_by_src.get(&id).cloned().unwrap_or_default(),
                node_id: id,
                class_type,
                title,
            })
        })
        .collect();

    (downstream_by_src, summaries)
}

/// Inspect a workflow (either LiteGraph UI format or ComfyUI API format).
pub fn inspect_workflow(workflow: &Value, object_info: Option<&ObjectInfoMap>) -> WorkflowInspection {
    let mut inspection = WorkflowInspection {
        is_api_format: is_api_format_json(workflow),
        image_nodes: Vec::new(),
        prompt_nodes: Vec::new(),
        seed_nodes: Vec::new(),
        node_summaries: Vec::new(),
        warnings: Vec::new(),
    };

    if let Some(nodes) = workflow.get("nodes").and_then(Value::as_array) {
        // Pre-convert UI workflow to API graph so we get accurately named widgets & resolved links.
        let empty_oi = ObjectInfoMap::new();
        let converted_api = convert_ui_to_api(workflow, object_info.unwrap_or(&empty_oi))
            .ok()
            .map(|(v, _)| v);
        let api_map = converted_api.as_ref().and_then(Value::as_object);

        let mut title_by_id: HashMap<String, String> = HashMap::new();
        let mut image_ids: HashSet<String> = HashSet::new();
        let mut prompt_ids: HashSet<String> = HashSet::new();

        // UI (LiteGraph) format.
        for node in nodes {
            let Some(class_type) = node.get("type").and_then(Value::as_str) else {
                inspection.warnings.push(format!(
                    "Node {:?} has no 'type'; skipped",
                    node.get("id")
                ));
                continue;
            };
            // Skip muted (2) or bypassed (4) nodes from active discovery.
            let mode = node.get("mode").and_then(Value::as_i64).unwrap_or(0);
            if mode == 2 || mode == 4 {
                continue;
            }
            let id = node
                .get("id")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string());
            let title = node_title(class_type, node.get("title"));
            title_by_id.insert(id.clone(), title.clone());
            let widgets = widgets_values_of(node);
            let connected = input_names_of(node);

            // Gather best-available named inputs map: converted API inputs + raw widgets_values object.
            let mut mapped_inputs = api_map
                .and_then(|m| m.get(&id))
                .and_then(|n| n.get("inputs"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(obj) = node.get("widgets_values").and_then(Value::as_object) {
                for (k, v) in obj {
                    mapped_inputs.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }

            if is_image_input_class(class_type, object_info) {
                let (field_name, filename, folder_type) = resolve_image_reference(
                    &mapped_inputs,
                    &widgets,
                    api_map,
                    object_info,
                    class_type,
                );
                let available_files = extract_combo_options(object_info, class_type, &field_name);
                image_ids.insert(id.clone());
                inspection.image_nodes.push(DiscoveredImageNode {
                    node_id: id.clone(),
                    class_type: class_type.to_string(),
                    title: title.clone(),
                    field_name,
                    current_filename: filename,
                    folder_type,
                    available_files,
                    downstream_connections: Vec::new(),
                });
            }

            let text_class = looks_like_text_class(class_type);
            let string_fields = find_string_widget_fields(object_info, class_type);
            if text_class || !string_fields.is_empty() {
                let field_name = string_fields
                    .first()
                    .cloned()
                    .unwrap_or_else(|| {
                        if class_type.starts_with("PrimitiveString") {
                            "value".to_string()
                        } else {
                            "text".to_string()
                        }
                    });
                let text = mapped_inputs
                    .get(&field_name)
                    .and_then(Value::as_str)
                    .or_else(|| widgets.first().and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let role = infer_prompt_role(&title, &connected);
                prompt_ids.insert(id.clone());
                inspection.prompt_nodes.push(DiscoveredPromptNode {
                    node_id: id.clone(),
                    class_type: class_type.to_string(),
                    title: title.clone(),
                    field_name,
                    current_text: text,
                    suggested_role: role,
                    downstream_connections: Vec::new(),
                });
            }

            for field in ["seed", "noise_seed"] {
                if let Some(seed) = mapped_inputs.get(field).and_then(Value::as_u64).or_else(|| {
                    if is_seed_class(class_type) {
                        widgets.first().and_then(Value::as_u64)
                    } else {
                        None
                    }
                }) {
                    inspection.seed_nodes.push(DiscoveredSeedNode {
                        node_id: id.clone(),
                        class_type: class_type.to_string(),
                        title: title.clone(),
                        field_name: field.to_string(),
                        current_seed: seed,
                    });
                    break;
                }
            }
        }

        if let Some(amap) = api_map {
            let (downstream_map, summaries) =
                build_connections_and_summaries(amap, &title_by_id, &image_ids, &prompt_ids);
            for img in &mut inspection.image_nodes {
                if let Some(conns) = downstream_map.get(&img.node_id) {
                    img.downstream_connections = conns.clone();
                }
            }
            for p in &mut inspection.prompt_nodes {
                if let Some(conns) = downstream_map.get(&p.node_id) {
                    p.downstream_connections = conns.clone();
                }
            }
            inspection.node_summaries = summaries;
        }
        return inspection;
    }

    // API format: iterate the prompt map.
    if let Some(obj) = workflow.as_object() {
        let mut title_by_id: HashMap<String, String> = HashMap::new();
        let mut image_ids: HashSet<String> = HashSet::new();
        let mut prompt_ids: HashSet<String> = HashSet::new();

        for (node_id, node) in obj {
            let Some(class_type) = node.get("class_type").and_then(Value::as_str) else {
                continue;
            };
            let inputs = node
                .get("inputs")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let title = node
                .get("_meta")
                .and_then(|m| m.get("title"))
                .and_then(Value::as_str)
                .unwrap_or(class_type)
                .to_string();
            title_by_id.insert(node_id.clone(), title.clone());

            if is_image_input_class(class_type, object_info) {
                let (field_name, filename, folder_type) = resolve_image_reference(
                    &inputs,
                    &[],
                    Some(obj),
                    object_info,
                    class_type,
                );
                let available_files = extract_combo_options(object_info, class_type, &field_name);
                image_ids.insert(node_id.clone());
                inspection.image_nodes.push(DiscoveredImageNode {
                    node_id: node_id.clone(),
                    class_type: class_type.to_string(),
                    title: title.clone(),
                    field_name,
                    current_filename: filename,
                    folder_type,
                    available_files,
                    downstream_connections: Vec::new(),
                });
            }

            let connected: Vec<String> = inputs
                .keys()
                .filter(|k| !k.starts_with('['))
                .filter(|k| !k.starts_with("__"))
                .cloned()
                .collect();
            let string_fields = find_string_widget_fields(object_info, class_type);
            if looks_like_text_class(class_type) || !string_fields.is_empty() {
                let field_name = string_fields
                    .iter()
                    .find(|f| inputs.get(*f).and_then(Value::as_str).is_some())
                    .cloned()
                    .or_else(|| {
                        PROMPT_OVERRIDE_FIELDS
                            .iter()
                            .copied()
                            .find(|f| inputs.get(*f).and_then(Value::as_str).is_some())
                            .map(String::from)
                    })
                    .unwrap_or_else(|| "text".to_string());
                let text = inputs
                    .get(&field_name)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let role = infer_prompt_role(&title, &connected);
                prompt_ids.insert(node_id.clone());
                inspection.prompt_nodes.push(DiscoveredPromptNode {
                    node_id: node_id.clone(),
                    class_type: class_type.to_string(),
                    title: title.clone(),
                    field_name,
                    current_text: text,
                    suggested_role: role,
                    downstream_connections: Vec::new(),
                });
            }

            for field in ["seed", "noise_seed"] {
                if let Some(seed) = inputs.get(field).and_then(Value::as_u64) {
                    inspection.seed_nodes.push(DiscoveredSeedNode {
                        node_id: node_id.clone(),
                        class_type: class_type.to_string(),
                        title: title.clone(),
                        field_name: field.to_string(),
                        current_seed: seed,
                    });
                }
            }
        }

        let (downstream_map, summaries) =
            build_connections_and_summaries(obj, &title_by_id, &image_ids, &prompt_ids);
        for img in &mut inspection.image_nodes {
            if let Some(conns) = downstream_map.get(&img.node_id) {
                img.downstream_connections = conns.clone();
            }
        }
        for p in &mut inspection.prompt_nodes {
            if let Some(conns) = downstream_map.get(&p.node_id) {
                p.downstream_connections = conns.clone();
            }
        }
        inspection.node_summaries = summaries;
    }

    inspection
}

fn is_seed_class(class_type: &str) -> bool {
    matches!(
        class_type,
        "KSampler" | "KSamplerAdvanced" | "RandomNoise" | "SamplerCustomAdvanced"
    )
}

/// Look up a single input spec by name, supporting both ComfyUI's nested
/// `input: {"required": {...}, "optional": {...}}` structure and flat maps.
fn lookup_input_spec<'a>(info: &'a crate::comfy::types::NodeObjectInfo, name: &str) -> Option<&'a Value> {
    let input = info.input.as_ref()?;
    if let Some(req) = input.get("required").and_then(Value::as_object) {
        if let Some(spec) = req.get(name) {
            return Some(spec);
        }
    }
    if let Some(opt) = input.get("optional").and_then(Value::as_object) {
        if let Some(spec) = opt.get(name) {
            return Some(spec);
        }
    }
    if name != "required" && name != "optional" && name != "hidden" {
        return input.get(name);
    }
    None
}

/// Collect ordered `(name, spec)` pairs for a node from `/object_info`.
fn collect_ordered_input_specs(info: &crate::comfy::types::NodeObjectInfo) -> Vec<(String, Option<Value>)> {
    let mut ordered: Vec<String> = Vec::new();
    if let Some(order) = &info.input_order {
        if let Some(req) = &order.required {
            ordered.extend(req.iter().cloned());
        }
        if let Some(opt) = &order.optional {
            ordered.extend(opt.iter().cloned());
        }
    }
    if ordered.is_empty() {
        if let Some(input) = &info.input {
            let mut found_nested = false;
            if let Some(req) = input.get("required").and_then(Value::as_object) {
                ordered.extend(req.keys().cloned());
                found_nested = true;
            }
            if let Some(opt) = input.get("optional").and_then(Value::as_object) {
                ordered.extend(opt.keys().cloned());
                found_nested = true;
            }
            if !found_nested {
                ordered.extend(input.keys().cloned());
            }
        }
    }
    ordered
        .into_iter()
        .map(|name| {
            let spec = lookup_input_spec(info, &name).cloned();
            (name, spec)
        })
        .collect()
}

/// Best-effort check whether a class exposes a free-form STRING widget input.
fn find_string_widget_fields(
    object_info: Option<&ObjectInfoMap>,
    class_type: &str,
) -> Vec<String> {
    let Some(oi) = object_info else {
        return Vec::new();
    };
    let Some(info) = oi.get(class_type) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, spec_opt) in collect_ordered_input_specs(info) {
        if PROMPT_EXCLUDE_FIELDS.contains(&key.as_str()) {
            continue;
        }
        let Some(spec) = spec_opt else {
            continue;
        };
        let spec_arr = spec.as_array();
        let Some(type_or) = spec_arr.and_then(|a| a.first()).or(Some(&spec)) else {
            continue;
        };
        let force_input = spec_arr
            .and_then(|a| a.get(1))
            .and_then(|c| c.get("forceInput"))
            .and_then(Value::as_bool)
            == Some(true);
        if force_input {
            continue;
        }
        if matches!(type_or, Value::String(t) if t.eq_ignore_ascii_case("STRING")) {
            out.push(key);
        }
    }
    out
}


// ---------------------------------------------------------------------------
// UI -> API conversion
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct LinkInfo {
    origin: String,
    origin_slot: usize,
}

/// Resolved value for one connected input.
enum Resolved {
    /// Pass-through to another active node's output (`[origin_id, slot]`).
    Link(Vec<Value>),
    /// Literal value to inline (PrimitiveNode etc.).
    Value(Value),
    /// Nothing available upstream.
    Null,
}

struct UiConverter<'a> {
    ui: &'a Value,
    oi: &'a ObjectInfoMap,
    warnings: &'a mut Vec<String>,
    node_index: HashMap<String, usize>,
    nodes: Vec<Value>,
    links: HashMap<String, LinkInfo>,
}

/// Convert a LiteGraph UI workflow JSON into a ComfyUI API-format prompt map.
pub fn convert_ui_to_api(
    ui_workflow: &Value,
    object_info: &ObjectInfoMap,
) -> Result<(Value, Vec<String>)> {
    if is_api_format_json(ui_workflow) {
        return Ok((ui_workflow.clone(), Vec::new()));
    }

    let nodes: Vec<Value> = ui_workflow
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut warnings: Vec<String> = Vec::new();

    let mut node_index = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if let Some(id) = n.get("id") {
            node_index.insert(id.to_string(), i);
        }
    }

    let mut conv = UiConverter {
        ui: ui_workflow,
        oi: object_info,
        warnings: &mut warnings,
        node_index,
        nodes,
        links: HashMap::new(),
    };
    conv.parse_links()?;

    let result = conv.build()?;
    Ok((result, warnings))
}

fn as_usize(value: Option<&Value>) -> usize {
    value
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
        .map(|v| v as usize)
        .unwrap_or(0)
}

impl<'a> UiConverter<'a> {
    /// Parse the workflow `links` field (array-of-arrays format).
    fn parse_links(&mut self) -> Result<()> {
        match self.ui.get("links") {
            Some(Value::Array(links)) => {
                for link in links {
                    let Some(arr) = link.as_array() else {
                        continue;
                    };
                    if arr.len() < 6 {
                        continue;
                    }
                    let link_id = arr[0].to_string();
                    self.links.insert(
                        link_id,
                        LinkInfo {
                            origin: arr[1].to_string(),
                            origin_slot: as_usize(arr.get(2)),
                        },
                    );
                }
                Ok(())
            }
            Some(Value::Object(map)) => {
                for (_, link) in map.iter() {
                    let Some(arr) = link.as_array() else {
                        continue;
                    };
                    if arr.len() < 6 {
                        continue;
                    }
                    let link_id = arr[0].to_string();
                    self.links.insert(
                        link_id,
                        LinkInfo {
                            origin: arr[1].to_string(),
                            origin_slot: as_usize(arr.get(2)),
                        },
                    );
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn find_node(&self, id: &str) -> Option<&Value> {
        self.node_index.get(id).map(|&i| &self.nodes[i])
    }

    /// Find the incoming link info for a given input slot index of a node.
    fn incoming_link(&self, node: &Value, slot: usize) -> Option<LinkInfo> {
        let arr = node.get("inputs").and_then(Value::as_array)?;
        let input = arr.get(slot)?;
        let link = input.get("link")?;
        if link.is_null() {
            return None;
        }
        self.links.get(&link.to_string()).cloned()
    }

    fn node_mode(node: &Value) -> i64 {
        node.get("mode").and_then(Value::as_i64).unwrap_or(0)
    }

    fn is_muted(node: &Value) -> bool {
        Self::node_mode(node) == 2
    }

    fn is_bypassed(node: &Value) -> bool {
        Self::node_mode(node) == 4
    }

    /// Resolve what feeds the origin output into a downstream input,
    /// passing through bypassed nodes, reroutes, and primitive nodes.
    fn resolve_source(&self, origin: &str, slot: usize) -> Resolved {
        self.resolve_source_with_visited(origin, slot, &mut HashSet::new())
    }

    fn resolve_source_with_visited(
        &self,
        origin: &str,
        slot: usize,
        visited: &mut HashSet<String>,
    ) -> Resolved {
        let Some(node) = self.find_node(origin) else {
            return Resolved::Null;
        };
        let Some(class_type) = node.get("type").and_then(Value::as_str) else {
            return Resolved::Null;
        };
        if visited.contains(origin) {
            return Resolved::Null;
        }
        visited.insert(origin.to_string());

        match class_type {
            "PrimitiveNode" => {
                // Inline the primitive's widget value.
                let widgets = widgets_values_of(node);
                if let Some(first) = widgets.first() {
                    Resolved::Value(first.clone())
                } else if let Some(v) = node
                    .get("widgets_values")
                    .and_then(|w| w.get("value"))
                {
                    Resolved::Value(v.clone())
                } else {
                    Resolved::Null
                }
            }
            "Reroute" => {
                let Some(incoming) = self.incoming_link(node, 0) else {
                    return Resolved::Null;
                };
                self.resolve_source_with_visited(&incoming.origin, incoming.origin_slot, visited)
            }
            _ => {
                if Self::is_muted(node) {
                    Resolved::Null
                } else if Self::is_bypassed(node) {
                    // Trace through the bypassed node's inputs.
                    let link = self
                        .incoming_link(node, slot)
                        .or_else(|| self.incoming_link(node, 0));
                    match link {
                        Some(info) => self
                            .resolve_source_with_visited(&info.origin, info.origin_slot, visited),
                        None => Resolved::Null,
                    }
                } else {
                    Resolved::Link(vec![Value::String(origin.to_string()), Value::from(slot)])
                }
            }
        }
    }

    fn build(&mut self) -> Result<Value> {
        // Track which node IDs actually feed outputs into another node via links.
        let referenced_origins: HashSet<String> = self
            .links
            .values()
            .map(|l| l.origin.clone())
            .collect();

        let mut result = Map::new();
        let node_count = self.nodes.len();
        for i in 0..node_count {
            let node = self.nodes[i].clone();
            let Some(class_type) = node.get("type").and_then(Value::as_str) else {
                continue;
            };
            if Self::is_muted(&node) {
                continue;
            }
            if Self::is_bypassed(&node) {
                continue;
            }
            if FRONTEND_ONLY_CLASSES.contains(&class_type) {
                continue;
            }

            let id = node
                .get("id")
                .map(|v| v.to_string())
                .unwrap_or_else(|| i.to_string());

            if !self.oi.is_empty() && self.oi.get(class_type).is_none() {
                let has_outgoing_links = referenced_origins.contains(&id);
                let has_declared_outputs = node
                    .get("outputs")
                    .and_then(Value::as_array)
                    .map(|arr| !arr.is_empty())
                    .unwrap_or(false);
                if !has_outgoing_links && !has_declared_outputs {
                    // Frontend-only virtual UI widget (e.g. rgthree bypasser/muter/label/bookmark)
                    // not registered on the ComfyUI backend: omit from API prompt.
                    self.warnings.push(format!(
                        "omitted frontend-only virtual node '{class_type}' (id {id})"
                    ));
                    continue;
                }
                self.warnings
                    .push(format!("unknown node '{class_type}' (id {id}) missing from object_info"));
            }
            if node.get("subgraph_id").is_some() {
                self.warnings
                    .push(format!("subgraph detected on node '{class_type}' (id {id})"));
            }

            let widgets = widgets_values_of(&node);
            let widgets_is_object = node
                .get("widgets_values")
                .map(|v| v.is_object())
                .unwrap_or(false);

            // Widget value map for this node.
            let widget_map: Map<String, Value> = if widgets_is_object {
                node.get("widgets_values")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default()
            } else {
                self.map_widget_values(class_type, &node, &widgets)
            };

            let mut inputs = Map::new();

            // 1) Linked inputs take precedence.
            if let Some(input_arr) = node.get("inputs").and_then(Value::as_array) {
                for input in input_arr {
                    let Some(name) = input.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let link_val = input.get("link");
                    if link_val.map(|v| v.is_null()).unwrap_or(true) {
                        continue;
                    }
                    let link_id = link_val.unwrap_or(&Value::Null).to_string();
                    let Some(info) = self.links.get(&link_id) else {
                        inputs.insert(name.to_string(), Value::Null);
                        continue;
                    };
                    match self.resolve_source(&info.origin, info.origin_slot) {
                        Resolved::Link(pair) => {
                            inputs.insert(name.to_string(), Value::Array(pair));
                        }
                        Resolved::Value(v) => {
                            inputs.insert(name.to_string(), v);
                        }
                        Resolved::Null => {
                            // Omit disconnected/muted links rather than inserting null.
                        }
                    }
                }
            }

            // 2) Widget-only values.
            for (name, value) in widget_map {
                if !inputs.contains_key(&name) {
                    inputs.insert(name, value);
                }
            }

            let mut out_node = Map::new();
            out_node.insert("class_type".into(), Value::String(class_type.to_string()));
            out_node.insert("inputs".into(), Value::Object(inputs));
            result.insert(id, Value::Object(out_node));
        }
        Ok(Value::Object(result))
    }

    /// Map positional `widgets_values` onto named widget inputs using
    /// `/object_info` ordering.
    fn map_widget_values(
        &mut self,
        class_type: &str,
        node: &Value,
        widgets: &[Value],
    ) -> Map<String, Value> {
        let mut out = Map::new();
        if widgets.is_empty() {
            return out;
        }

        let Some(info) = self.oi.get(class_type) else {
            // Unknown custom node: best-effort positional mapping via the
            // node's declared inputs, but still record a warning.
            let names: Vec<String> = input_names_of(node);
            if names.is_empty() {
                return out;
            }
            let pairs: Vec<(String, Option<Value>)> =
                names.into_iter().map(|n| (n, None)).collect();
            self.consume_widgets(&mut out, &pairs, widgets, true);
            return out;
        };

        let pairs = collect_ordered_input_specs(info);
        self.consume_widgets(&mut out, &pairs, widgets, false);
        out
    }

    /// Consume positional widget values according to ordered widget specs,
    /// including recursive expansion of ComfyUI V3 `COMFY_DYNAMICCOMBO_V3`
    /// conditional sub-widgets flattened with dot-notation keys.
    fn consume_widgets(
        &mut self,
        out: &mut Map<String, Value>,
        pairs: &[(String, Option<Value>)],
        widgets: &[Value],
        treat_all_as_widget: bool,
    ) {
        let mut cursor = 0usize;
        self.consume_widgets_recursive(out, pairs, widgets, &mut cursor, "", treat_all_as_widget);
    }

    fn consume_widgets_recursive(
        &mut self,
        out: &mut Map<String, Value>,
        pairs: &[(String, Option<Value>)],
        widgets: &[Value],
        cursor: &mut usize,
        prefix: &str,
        treat_all_as_widget: bool,
    ) {
        for (name, spec) in pairs {
            let is_dynamic_combo = spec.as_ref().map(spec_is_dynamic_combo).unwrap_or(false);
            let is_w = if treat_all_as_widget {
                true
            } else {
                is_dynamic_combo || spec.as_ref().map(spec_is_widget).unwrap_or(false)
            };
            if !is_w {
                continue;
            }
            if *cursor >= widgets.len() {
                break;
            }
            let full_key = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{}.{}", prefix, name)
            };
            let val = widgets[*cursor].clone();
            out.insert(full_key.clone(), val.clone());
            *cursor += 1;

            // ComfyUI V3 dynamic combo (`COMFY_DYNAMICCOMBO_V3`):
            // expand conditional sub-widgets for the active option key.
            if is_dynamic_combo {
                if let Some(selected_key) = val.as_str() {
                    if let Some(sub_pairs) =
                        spec.as_ref().and_then(|s| extract_dynamic_combo_sub_specs(s, selected_key))
                    {
                        self.consume_widgets_recursive(
                            out,
                            &sub_pairs,
                            widgets,
                            cursor,
                            &full_key,
                            false,
                        );
                    }
                }
                continue;
            }

            // Skip LiteGraph UI-only trailing widget entries:
            // 1) control_after_generate following seed-like widgets
            // 2) "image" upload button placeholder following image_upload widgets
            if let Some(next) = widgets.get(*cursor) {
                let name_seed_like = name == "seed" || name == "noise_seed";
                let cfg_obj = spec
                    .as_ref()
                    .and_then(|s| s.as_array())
                    .and_then(|arr| arr.get(1))
                    .and_then(Value::as_object);
                let ctrl_cfg = cfg_obj
                    .and_then(|cfg| cfg.get("control_after_generate"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let img_upload = cfg_obj
                    .and_then(|cfg| cfg.get("image_upload"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_ctrl = next
                    .as_str()
                    .map(|s| CONTROL_STRINGS.contains(&s))
                    .unwrap_or(false);
                if is_ctrl && (name_seed_like || ctrl_cfg) {
                    *cursor += 1;
                } else if img_upload && next.as_str() == Some("image") {
                    *cursor += 1;
                }
            }
        }
    }
}

/// Returns true when a `/object_info` input spec is a ComfyUI V3 dynamic combo.
fn spec_is_dynamic_combo(spec: &Value) -> bool {
    spec.as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        == Some("COMFY_DYNAMICCOMBO_V3")
}

/// Extract ordered sub-input `(name, spec)` pairs for a selected option key
/// inside a `COMFY_DYNAMICCOMBO_V3` spec.
fn extract_dynamic_combo_sub_specs(
    spec: &Value,
    selected_key: &str,
) -> Option<Vec<(String, Option<Value>)>> {
    let cfg = spec.as_array()?.get(1)?.as_object()?;
    let options = cfg.get("options")?.as_array()?;
    let matched = options.iter().find(|opt| {
        opt.get("key")
            .and_then(Value::as_str)
            .map(|k| k == selected_key)
            .unwrap_or(false)
    })?;

    let inputs_container = matched.get("inputs").and_then(Value::as_object);
    let mut pairs: Vec<(String, Option<Value>)> = Vec::new();

    if let Some(inputs_obj) = inputs_container {
        let mut found_nested = false;
        if let Some(req) = inputs_obj.get("required").and_then(Value::as_object) {
            found_nested = true;
            if let Some(order) = inputs_obj
                .get("input_order")
                .and_then(|o| o.get("required"))
                .and_then(Value::as_array)
            {
                for k in order.iter().filter_map(Value::as_str) {
                    pairs.push((k.to_string(), req.get(k).cloned()));
                }
            } else {
                for (k, v) in req {
                    pairs.push((k.clone(), Some(v.clone())));
                }
            }
        }
        if let Some(opt) = inputs_obj.get("optional").and_then(Value::as_object) {
            found_nested = true;
            if let Some(order) = inputs_obj
                .get("input_order")
                .and_then(|o| o.get("optional"))
                .and_then(Value::as_array)
            {
                for k in order.iter().filter_map(Value::as_str) {
                    pairs.push((k.to_string(), opt.get(k).cloned()));
                }
            } else {
                for (k, v) in opt {
                    pairs.push((k.clone(), Some(v.clone())));
                }
            }
        }
        if !found_nested {
            for (k, v) in inputs_obj {
                if k == "hidden" || k == "input_order" {
                    continue;
                }
                pairs.push((k.clone(), Some(v.clone())));
            }
        }
    } else if let Some(req) = matched.get("required").and_then(Value::as_object) {
        for (k, v) in req {
            pairs.push((k.clone(), Some(v.clone())));
        }
    }

    Some(pairs)
}

/// Determine whether a widget spec represents a widget value slot.
fn spec_is_widget(spec: &Value) -> bool {
    let spec_arr = spec.as_array();
    let Some(type_or) = spec_arr.and_then(|a| a.first()).or(Some(spec)) else {
        return false;
    };
    let config = spec_arr.and_then(|a| a.get(1));
    if let Some(cfg) = config.and_then(Value::as_object) {
        if cfg.get("forceInput").and_then(Value::as_bool) == Some(true) {
            return false;
        }
    }
    match type_or {
        Value::Array(_) => true, // COMBO
        Value::String(t) => matches!(
            t.as_str(),
            "INT" | "FLOAT" | "STRING" | "BOOLEAN" | "COMBO" | "COMFY_DYNAMICCOMBO_V3"
        ),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Overrides / seed injection
// ---------------------------------------------------------------------------

/// Apply prompt overrides and seed injection to an API-format prompt map.
pub fn apply_overrides_to_api_prompt(
    api_prompt: &Value,
    prompt_overrides: &BTreeMap<String, String>,
    seed_mode: SeedMode,
    fixed_seed: u64,
) -> Result<Value> {
    let mut api = api_prompt.clone();
    let obj = api
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("API prompt is not a JSON object"))?;

    for (key, text) in prompt_overrides {
        let (node_id, field) = match key.split_once(':') {
            Some((n, f)) => (n.to_string(), Some(f.to_string())),
            None => (key.clone(), None),
        };
        let Some(node) = obj.get_mut(&node_id) else {
            continue;
        };
        let Some(inputs) = node
            .as_object_mut()
            .and_then(|n| n.get_mut("inputs"))
            .and_then(|v| v.as_object_mut())
        else {
            continue;
        };
        let target_field = match field {
            Some(f) => f,
            None => PROMPT_OVERRIDE_FIELDS
                .iter()
                .copied()
                .find(|f| inputs.contains_key(*f))
                .map(String::from)
                .unwrap_or_else(|| "text".to_string()),
        };
        inputs.insert(target_field, Value::String(text.clone()));
    }

    // Seed handling across all nodes (including dotted V3 sub-keys like `sampling_mode.seed`).
    let mut rng = rand::thread_rng();
    for (_id, node) in obj.iter_mut() {
        if let Some(inputs) = node
            .as_object_mut()
            .and_then(|n| n.get_mut("inputs"))
            .and_then(|v| v.as_object_mut())
        {
            for (name, value) in inputs.iter_mut() {
                let is_seed_key = name == "seed"
                    || name == "noise_seed"
                    || name.ends_with(".seed")
                    || name.ends_with(".noise_seed");
                if !is_seed_key {
                    continue;
                }
                if value.is_array() || !value.is_number() {
                    // Linked seeds are `[node_id, slot]` arrays: leave untouched.
                    continue;
                }
                let new_seed = match seed_mode {
                    SeedMode::Fixed => fixed_seed,
                    SeedMode::Randomize => rng.gen_range(1u64..=9_007_199_254_740_991u64),
                };
                *value = Value::from(new_seed);
            }
        }
    }

    Ok(api)
}

/// Image override entry: target filename plus optional resolved ComfyUI folder type
/// (`"input"`, `"output"`, `"temp"`) so nodes with a `source` / `folder_type` widget
/// (such as `LoadImageWithMetadataNode`) stay consistent during validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageOverride {
    pub filename: String,
    pub folder_type: Option<String>,
}

/// Apply image filename (and matching `source`/`folder_type`) overrides
/// (`"{node_id}:{field_name}" -> ImageOverride`) to an API prompt.
pub fn apply_image_overrides_to_api_prompt(
    api_prompt: &Value,
    image_overrides: &BTreeMap<String, ImageOverride>,
) -> Result<Value> {
    let mut api = api_prompt.clone();
    let obj = api
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("API prompt is not a JSON object"))?;

    for (key, ov) in image_overrides {
        let (node_id, field) = match key.split_once(':') {
            Some((n, f)) => (n, f),
            None => (key.as_str(), "image"),
        };
        let Some(inputs) = obj
            .get_mut(node_id)
            .and_then(Value::as_object_mut)
            .and_then(|n| n.get_mut("inputs"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        inputs.insert(field.to_string(), Value::String(ov.filename.clone()));

        if let Some(ref ftype) = ov.folder_type {
            if matches!(ftype.as_str(), "input" | "output" | "temp") {
                for src_key in ["source", "folder_type", "type"] {
                    let should_update = inputs
                        .get(src_key)
                        .and_then(Value::as_str)
                        .map(|cur| matches!(cur, "input" | "output" | "temp"))
                        .unwrap_or(false);
                    if should_update {
                        inputs.insert(src_key.to_string(), Value::String(ftype.clone()));
                    }
                }
            }
        }
    }
    Ok(api)
}

const PROMPT_OVERRIDE_FIELDS: &[&str] = &["text", "prompt", "string", "value"];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comfy::types::{extract_outputs_from_history_outputs, InputOrder, NodeObjectInfo};
    use serde_json::json;

    fn oi_entry(specs: &[(&str, Value)], required: &[&str]) -> NodeObjectInfo {
        let mut input = Map::new();
        for (name, spec) in specs {
            input.insert(name.to_string(), spec.clone());
        }
        NodeObjectInfo {
            input: Some(input),
            input_order: Some(InputOrder {
                required: Some(required.iter().map(|s| s.to_string()).collect()),
                optional: Some(Vec::new()),
            }),
            output: None,
            output_name: None,
            display_name: None,
        }
    }

    fn basic_object_info() -> ObjectInfoMap {
        let mut map: ObjectInfoMap = HashMap::new();
        map.insert(
            "CheckpointLoaderSimple".into(),
            oi_entry(
                &[("ckpt_name", json!(["STRING", {}]))],
                &["ckpt_name"],
            ),
        );
        map.insert(
            "LoadImage".into(),
            oi_entry(
                &[("image", json!(["STRING", {"image_upload": true}]))],
                &["image"],
            ),
        );
        map.insert(
            "CLIPTextEncode".into(),
            oi_entry(&[("text", json!(["STRING", {}]))], &["text"]),
        );
        map.insert(
            "KSampler".into(),
            oi_entry(
                &[
                    ("seed", json!(["INT", {"control_after_generate": true}])),
                    ("steps", json!(["INT", {}])),
                    ("cfg", json!(["FLOAT", {}])),
                    ("sampler_name", json!([["euler", "ddim"], {}])),
                    ("scheduler", json!([["normal", "karras"], {}])),
                    ("denoise", json!(["FLOAT", {}])),
                ],
                &[
                    "seed",
                    "steps",
                    "cfg",
                    "sampler_name",
                    "scheduler",
                    "denoise",
                ],
            ),
        );
        map.insert(
            "VAEDecode".into(),
            oi_entry(
                &[
                    ("samples", json!("LATENT")),
                    ("vae", json!("VAE")),
                ],
                &["samples", "vae"],
            ),
        );
        map.insert(
            "SaveImage".into(),
            oi_entry(
                &[
                    ("images", json!("IMAGE")),
                    ("filename_prefix", json!(["STRING", {}])),
                ],
                &["images", "filename_prefix"],
            ),
        );
        map
    }

    #[test]
    fn convert_basic_txt2img_and_load_image_ui_to_api() {
        let oi = basic_object_info();
        let ui = json!({
            "nodes": [
                {"id": 1, "type": "CheckpointLoaderSimple", "title": "ckpt",
                 "widgets_values": ["checkpoints/sd_xl_base_1.0.safetensors"]},
                {"id": 2, "type": "LoadImage", "title": "load image",
                 "widgets_values": ["my_image.png"]},
                {"id": 3, "type": "CLIPTextEncode", "title": "positive",
                 "widgets_values": ["a cute cat on a beach"]},
                {"id": 4, "type": "CLIPTextEncode", "title": "Negative",
                 "widgets_values": ["ugly hands, deformed"]},
                {"id": 5, "type": "KSampler", "title": "KSampler",
                 "inputs": [
                    {"name": "model", "link": 11},
                    {"name": "positive", "link": 12},
                    {"name": "negative", "link": 13},
                    {"name": "seed", "link": null},
                    {"name": "steps", "link": null},
                    {"name": "cfg", "link": null},
                    {"name": "sampler_name", "link": null},
                    {"name": "scheduler", "link": null},
                    {"name": "denoise", "link": null}
                 ],
                 "widgets_values": [42, "randomize", 20, 8, "euler", "normal", 1.0]},
                {"id": 6, "type": "VAEDecode",
                 "inputs": [{"name": "samples", "link": 14}, {"name": "vae", "link": 15}],
                 "widgets_values": []},
                {"id": 7, "type": "SaveImage",
                 "inputs": [{"name": "images", "link": 16}],
                 "widgets_values": ["output/image"]},
                {"id": 8, "type": "Note", "title": "notes", "widgets_values": ["hello"]},
            ],
            "links": [
                [11, 1, 0, 5, 0, "MODEL"],
                [12, 3, 0, 5, 1, "CONDITIONING"],
                [13, 4, 0, 5, 2, "CONDITIONING"],
                [14, 5, 0, 6, 0, "LATENT"],
                [15, 1, 2, 6, 1, "VAE"],
                [16, 6, 0, 7, 0, "IMAGE"],
            ]
        });

        let (api, warnings) = convert_ui_to_api(&ui, &oi).expect("conversion failed");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

        assert_eq!(
            api["1"]["inputs"]["ckpt_name"].as_str(),
            Some("checkpoints/sd_xl_base_1.0.safetensors")
        );
        assert_eq!(api["2"]["inputs"]["image"].as_str(), Some("my_image.png"));
        assert_eq!(api["3"]["inputs"]["text"].as_str(), Some("a cute cat on a beach"));
        assert_eq!(api["4"]["inputs"]["text"].as_str(), Some("ugly hands, deformed"));

        assert_eq!(api["5"]["inputs"]["seed"], json!(42));
        assert_eq!(api["5"]["inputs"]["steps"], json!(20));
        assert_eq!(api["5"]["inputs"]["cfg"], json!(8));
        assert_eq!(api["5"]["inputs"]["sampler_name"], json!("euler"));
        assert_eq!(api["5"]["inputs"]["scheduler"], json!("normal"));
        assert_eq!(api["5"]["inputs"]["denoise"], json!(1.0));
        assert_eq!(api["5"]["inputs"]["model"], json!(["1", 0]));
        assert_eq!(api["5"]["inputs"]["positive"], json!(["3", 0]));
        assert_eq!(api["5"]["inputs"]["negative"], json!(["4", 0]));
        assert!(api["5"]["inputs"].get("control_after_generate").is_none());

        assert_eq!(api["6"]["inputs"]["samples"], json!(["5", 0]));
        assert_eq!(api["6"]["inputs"]["vae"], json!(["1", 2]));
        assert_eq!(api["7"]["inputs"]["images"], json!(["6", 0]));
        assert_eq!(api["7"]["inputs"]["filename_prefix"], json!("output/image"));

        assert!(api.get("8").is_none(), "Note node must be omitted");
    }

    #[test]
    fn convert_reroute_and_bypass_and_mute() {
        let oi = basic_object_info();
        let ui = json!({
            "nodes": [
                {"id": 10, "type": "CLIPTextEncode", "title": "src",
                 "widgets_values": ["from-source"]},
                {"id": 20, "type": "Reroute",
                 "inputs": [{"name": "input_0", "link": 21}]},
                {"id": 30, "type": "CLIPTextEncode", "title": "dst",
                 "inputs": [{"name": "text", "link": 22}]},
                {"id": 40, "type": "CLIPTextEncode", "title": "bypass-src",
                 "widgets_values": ["through-bypass"]},
                {"id": 50, "type": "CLIPTextEncode", "title": "bypassed", "mode": 4,
                 "inputs": [{"name": "text", "link": 51}],
                 "widgets_values": ["should-not-appear"]},
                {"id": 60, "type": "CLIPTextEncode", "title": "bypass-dst",
                 "inputs": [{"name": "text", "link": 52}]},
                {"id": 70, "type": "CLIPTextEncode", "title": "muted", "mode": 2,
                 "widgets_values": ["muted-value"]}
            ],
            "links": [
                [21, 10, 0, 20, 0, "STRING"],
                [22, 20, 0, 30, 0, "STRING"],
                [51, 40, 0, 50, 0, "STRING"],
                [52, 50, 0, 60, 0, "STRING"]
            ]
        });

        let (api, _) = convert_ui_to_api(&ui, &oi).expect("conversion failed");

        assert!(api.get("20").is_none(), "Reroute must not appear in API output");
        assert!(api.get("50").is_none(), "bypassed node must not appear in API output");
        assert!(api.get("70").is_none(), "muted node must not appear in API output");

        assert_eq!(api["30"]["inputs"]["text"], json!(["10", 0]));
        assert_eq!(api["60"]["inputs"]["text"], json!(["40", 0]));
    }

    #[test]
    fn convert_primitive_node_inlining() {
        let oi = basic_object_info();
        let ui = json!({
            "nodes": [
                {"id": 5, "type": "PrimitiveNode", "widgets_values": ["MyPrompt"]},
                {"id": 6, "type": "CLIPTextEncode",
                 "inputs": [{"name": "text", "link": 6}],
                 "widgets_values": []}
            ],
            "links": [[6, 5, 0, 6, 0, "STRING"]]
        });

        let (api, _) = convert_ui_to_api(&ui, &oi).expect("conversion failed");
        assert!(api.get("5").is_none(), "PrimitiveNode must not appear in API output");
        assert_eq!(api["6"]["inputs"]["text"], json!("MyPrompt"));
    }

    #[test]
    fn inspect_workflow_discovers_image_prompt_and_seed_nodes() {
        let oi = basic_object_info();
        let ui = json!({
            "nodes": [
                {"id": 2, "type": "LoadImage", "widgets_values": ["my_image.png"]},
                {"id": 3, "type": "CLIPTextEncode", "title": "positive",
                 "widgets_values": ["a cat"]},
                {"id": 4, "type": "CLIPTextEncode", "title": "Negative",
                 "widgets_values": ["bad"]},
                {"id": 5, "type": "KSampler",
                 "widgets_values": [42, 20, 8, "euler", "normal", 1.0]}
            ]
        });

        let inspection = inspect_workflow(&ui, Some(&oi));
        assert!(!inspection.is_api_format);
        assert_eq!(inspection.image_nodes.len(), 1);
        assert_eq!(inspection.image_nodes[0].current_filename, "my_image.png");
        assert_eq!(inspection.prompt_nodes.len(), 2);
        let positive = inspection
            .prompt_nodes
            .iter()
            .find(|n| n.suggested_role == PromptSlotRole::Positive)
            .expect("positive prompt node");
        assert_eq!(positive.current_text, "a cat");
        let negative = inspection
            .prompt_nodes
            .iter()
            .find(|n| n.suggested_role == PromptSlotRole::Negative)
            .expect("negative prompt node");
        assert_eq!(negative.current_text, "bad");
        assert_eq!(inspection.seed_nodes.len(), 1);
        assert_eq!(inspection.seed_nodes[0].current_seed, 42);
        assert_eq!(inspection.seed_nodes[0].field_name, "seed");

        // Same discovery on API-format input.
        let api = json!({
            "2": {"class_type": "LoadImage", "inputs": {"image": "my_image.png"}},
            "3": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat"}},
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": "bad"}, "_meta": {"title": "Negative"}},
            "5": {"class_type": "KSampler", "inputs": {"seed": 42, "steps": 20}}
        });
        let insp_api = inspect_workflow(&api, Some(&oi));
        assert!(insp_api.is_api_format);
        assert_eq!(insp_api.image_nodes.len(), 1);
        assert_eq!(insp_api.image_nodes[0].current_filename, "my_image.png");
        assert_eq!(insp_api.prompt_nodes.len(), 2);
        assert!(insp_api
            .prompt_nodes
            .iter()
            .any(|n| n.suggested_role == PromptSlotRole::Negative));
        assert_eq!(insp_api.seed_nodes.len(), 1);
        assert_eq!(insp_api.seed_nodes[0].current_seed, 42);

        // Inspection must also work without object_info.
        let insp_no_oi = inspect_workflow(&ui, None);
        assert_eq!(insp_no_oi.prompt_nodes.len(), 2);
        assert_eq!(insp_no_oi.seed_nodes.len(), 1);
    }

    #[test]
    fn apply_overrides_updates_prompts_and_seed() {
        let api = json!({
            "1": {"class_type": "CLIPTextEncode", "inputs": {"text": "old prompt"}},
            "5": {"class_type": "KSampler", "inputs": {"seed": 42, "noise_seed": [2, 1]}}
        });

        let mut overrides: BTreeMap<String, String> = BTreeMap::new();
        overrides.insert("1".to_string(), "new prompt".to_string());

        let fixed =
            apply_overrides_to_api_prompt(&api, &overrides, SeedMode::Fixed, 123456).unwrap();
        assert_eq!(fixed["1"]["inputs"]["text"], json!("new prompt"));
        assert_eq!(fixed["5"]["inputs"]["seed"], json!(123456));
        // Linked seed must stay untouched.
        assert_eq!(fixed["5"]["inputs"]["noise_seed"], json!([2, 1]));

        let randomized =
            apply_overrides_to_api_prompt(&api, &overrides, SeedMode::Randomize, 123456).unwrap();
        let seed = randomized["5"]["inputs"]["seed"]
            .as_u64()
            .expect("randomized seed");
        assert!(seed >= 1 && seed <= 9_007_199_254_740_991, "seed out of range: {seed}");
        assert_eq!(randomized["5"]["inputs"]["noise_seed"], json!([2, 1]));
    }

    #[test]
    fn extract_outputs_handles_images_gifs_and_videos() {
        let outputs = json!({
            "9": {
                "images": [{"filename": "img.png", "subfolder": "", "type": "output"}],
                "gifs": [{"filename": "anim.gif"}],
                "videos": [
                    {"filename": "clip.MP4", "type": "output"},
                    {"filename": "stream", "format": "video/webm"}
                ]
            }
        });

        let refs = extract_outputs_from_history_outputs(&outputs);
        assert_eq!(refs.len(), 4);
        assert!(!refs.iter().find(|r| r.filename == "img.png").unwrap().is_video);
        assert!(!refs.iter().find(|r| r.filename == "anim.gif").unwrap().is_video);
        assert!(refs.iter().find(|r| r.filename == "clip.MP4").unwrap().is_video);
        let webm = refs.iter().find(|r| r.filename == "stream").unwrap();
        assert!(webm.is_video);
        assert_eq!(webm.format.as_deref(), Some("video/webm"));
        assert_eq!(refs.iter().find(|r| r.filename == "img.png").unwrap().node_id, "9");
    }

    #[test]
    fn convert_real_nested_object_info_schema() {
        let oi_json = json!({
            "LoadImage": {
                "input": {
                    "required": {
                        "image": [["sample.png", "other.png"], {"image_upload": true}]
                    }
                },
                "input_order": { "required": ["image"] }
            },
            "PrimitiveStringMultiline": {
                "input": {
                    "required": {
                        "value": ["STRING", {"multiline": true}]
                    }
                },
                "input_order": { "required": ["value"] }
            },
            "KSampler": {
                "input": {
                    "required": {
                        "model": ["MODEL"],
                        "seed": ["INT", {"default": 0, "control_after_generate": true}],
                        "steps": ["INT", {"default": 20}]
                    }
                },
                "input_order": { "required": ["model", "seed", "steps"] }
            }
        });
        let oi: ObjectInfoMap = serde_json::from_value(oi_json).unwrap();
        let ui = json!({
            "nodes": [
                {"id": 1, "type": "LoadImage", "widgets_values": ["sample.png", "image"]},
                {"id": 2, "type": "PrimitiveStringMultiline", "title": "Positive Prompt", "widgets_values": ["cinematic sunrise"]},
                {"id": 3, "type": "KSampler", "widgets_values": [777, "randomize", 25]}
            ],
            "links": []
        });
        let (api, warnings) = convert_ui_to_api(&ui, &oi).unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(api["1"]["inputs"]["image"], json!("sample.png"));
        assert_eq!(api["2"]["inputs"]["value"], json!("cinematic sunrise"));
        assert_eq!(api["3"]["inputs"]["seed"], json!(777));
        assert_eq!(api["3"]["inputs"]["steps"], json!(25));

        let insp = inspect_workflow(&ui, Some(&oi));
        assert_eq!(insp.prompt_nodes.len(), 1);
        assert_eq!(insp.prompt_nodes[0].field_name, "value");
        assert_eq!(insp.prompt_nodes[0].current_text, "cinematic sunrise");
    }

    #[test]
    fn inspect_image_nodes_skips_input_token_and_handles_multiple_paths_and_links() {
        let oi_json = json!({
            "LoadImage": {
                "input": { "required": { "image": [["a.png"], {"image_upload": true}] } },
                "input_order": { "required": ["image"] }
            },
            "CustomLoadImageFolderFirst": {
                "input": {
                    "required": {
                        "folder_type": [["input", "output"], {}],
                        "image": [["hero.png"], {"image_upload": true}]
                    }
                },
                "input_order": { "required": ["folder_type", "image"] }
            },
            "LoadImageFromPath": {
                "input": { "required": { "image_path": ["STRING", {}] } },
                "input_order": { "required": ["image_path"] }
            },
            "PrimitiveString": {
                "input": { "required": { "value": ["STRING", {}] } },
                "input_order": { "required": ["value"] }
            }
        });
        let oi: ObjectInfoMap = serde_json::from_value(oi_json).unwrap();
        let ui = json!({
            "nodes": [
                // 1) Folder type first in widgets_values array ("input" MUST NOT be chosen!)
                {"id": 1, "type": "CustomLoadImageFolderFirst", "title": "Ref A", "widgets_values": ["input", "hero.png"]},
                // 2) Object-shaped widgets_values where "folder_type": "input" sorts before "image"
                {"id": 2, "type": "LoadImage", "title": "Ref B", "widgets_values": {"folder_type": "input", "image": "sub/pose.webp"}},
                // 3) Full local Windows path
                {"id": 3, "type": "LoadImageFromPath", "title": "Local Ref", "widgets_values": ["F:\\images\\ref_local.png"]},
                // 4) Linked from PrimitiveString
                {"id": 4, "type": "PrimitiveString", "widgets_values": ["C:\\data\\linked_ref.jpg"]},
                {"id": 5, "type": "LoadImageFromPath", "title": "Linked Ref", "inputs": [{"name": "image_path", "type": "STRING", "link": 10}], "widgets_values": [""]},
                // 5) Unknown custom image node without object_info, array starts with "input"
                {"id": 6, "type": "UnknownLoadImageNode", "title": "Unknown Ref", "widgets_values": ["input", "fallback_pic.png [output]"]}
            ],
            "links": [
                [10, 4, 0, 5, 0, "STRING"]
            ]
        });

        let insp = inspect_workflow(&ui, Some(&oi));
        assert_eq!(insp.image_nodes.len(), 5);
        assert_eq!(insp.image_nodes[0].current_filename, "hero.png");
        assert_eq!(insp.image_nodes[0].folder_type, "input");
        assert_eq!(insp.image_nodes[1].current_filename, "sub/pose.webp");
        assert_eq!(insp.image_nodes[2].current_filename, "F:\\images\\ref_local.png");
        assert_eq!(insp.image_nodes[3].current_filename, "C:\\data\\linked_ref.jpg");
        assert_eq!(insp.image_nodes[4].current_filename, "fallback_pic.png");
        assert_eq!(insp.image_nodes[4].folder_type, "output");
    }

    #[test]
    fn convert_omits_rgthree_fast_groups_bypasser_and_unknown_virtual_ui_nodes() {
        let oi = basic_object_info();
        let ui = json!({
            "nodes": [
                {"id": 1, "type": "CLIPTextEncode", "mode": 0, "widgets_values": ["hello"]},
                {"id": 38, "type": "Fast Groups Bypasser (rgthree)", "mode": 0, "widgets_values": []},
                {"id": 39, "type": "SomeOtherFrontendWidget", "mode": 0, "outputs": [], "widgets_values": ["label text"]},
                {"id": 40, "type": "SaveImage", "mode": 4, "widgets_values": ["bypassed_by_group"]}
            ],
            "links": []
        });
        let (api, warnings) = convert_ui_to_api(&ui, &oi).unwrap();
        let obj = api.as_object().unwrap();
        assert!(obj.contains_key("1"));
        assert!(!obj.contains_key("38"), "Fast Groups Bypasser must be omitted");
        assert!(!obj.contains_key("39"), "output-less unknown UI widget must be omitted");
        assert!(!obj.contains_key("40"), "bypassed node must be omitted");
        assert!(warnings.iter().any(|w| w.contains("SomeOtherFrontendWidget")));
    }

    #[test]
    fn inspect_load_image_with_metadata_subfolder_filter_does_not_duplicate_path() {
        let oi_json = json!({
            "LoadImageWithMetadataNode": {
                "input": {
                    "required": {
                        "source": [["input", "output"], {"default": "input"}],
                        "subfolder": [["(all)", "(root)", "h3_edit"], {"default": "(all)"}],
                        "sort_by": [["newest", "oldest"], {"default": "newest"}],
                        "image": [["p_01.jpg", "h3_edit/p_02.jpg"], {"image_upload": true}]
                    }
                },
                "input_order": { "required": ["source", "subfolder", "sort_by", "image"] }
            }
        });
        let oi: ObjectInfoMap = serde_json::from_value(oi_json).unwrap();
        let ui = json!({
            "nodes": [
                {
                    "id": 10,
                    "type": "LoadImageWithMetadataNode",
                    "title": "Load Image With Metadata (all)",
                    "widgets_values": ["output", "(all)", "newest", "p_01.jpg", "image"]
                },
                {
                    "id": 11,
                    "type": "LoadImageWithMetadataNode",
                    "title": "Load Image With Metadata (root)",
                    "widgets_values": ["input", "(root)", "newest", "root_img.png", "image"]
                },
                {
                    "id": 12,
                    "type": "LoadImageWithMetadataNode",
                    "title": "Load Image With Metadata (subfolder)",
                    "widgets_values": ["output", "h3_edit", "newest", "h3_edit/p_02.jpg", "image"]
                },
                {
                    "id": 13,
                    "type": "LoadImageWithMetadataNode",
                    "title": "Load Image With Metadata (nested same-name dir)",
                    "widgets_values": ["output", "h3_edit", "newest", "h3_edit/h3_edit/p_03.jpg", "image"]
                }
            ],
            "links": []
        });

        let insp = inspect_workflow(&ui, Some(&oi));
        assert_eq!(insp.image_nodes.len(), 4);

        assert_eq!(insp.image_nodes[0].folder_type, "output");
        assert_eq!(insp.image_nodes[0].current_filename, "p_01.jpg");

        assert_eq!(insp.image_nodes[1].folder_type, "input");
        assert_eq!(insp.image_nodes[1].current_filename, "root_img.png");

        assert_eq!(insp.image_nodes[2].folder_type, "output");
        assert_eq!(insp.image_nodes[2].current_filename, "h3_edit/p_02.jpg");

        assert_eq!(insp.image_nodes[3].folder_type, "output");
        assert_eq!(insp.image_nodes[3].current_filename, "h3_edit/h3_edit/p_03.jpg");
    }

    #[test]
    fn convert_v3_dynamic_combo_text_generate_v2_preserves_mtp_alignment() {
        let oi_json = json!({
            "TextGenerateV2": {
                "input": {
                    "required": {
                        "clip": ["CLIP"],
                        "prompt": ["STRING", {"multiline": true}],
                        "max_length": ["INT", {"default": 512}],
                        "sampling_mode": [
                            "COMFY_DYNAMICCOMBO_V3",
                            {
                                "options": [
                                    {
                                        "key": "on",
                                        "inputs": {
                                            "required": {
                                                "temperature": ["FLOAT", {"default": 0.7}],
                                                "top_k": ["INT", {"default": 64}],
                                                "top_p": ["FLOAT", {"default": 0.95}],
                                                "min_p": ["FLOAT", {"default": 0.05}],
                                                "repetition_penalty": ["FLOAT", {"default": 1.05}],
                                                "presence_penalty": ["FLOAT", {"default": 0.0}],
                                                "seed": ["INT", {"default": 0, "control_after_generate": true}]
                                            }
                                        }
                                    },
                                    {
                                        "key": "off",
                                        "inputs": {}
                                    }
                                ]
                            }
                        ]
                    },
                    "optional": {
                        "thinking": ["BOOLEAN", {"default": false}],
                        "use_default_template": ["BOOLEAN", {"default": true}],
                        "mtp": ["COMBO", {"options": ["auto", "off", "2", "3", "4", "5", "tree2s1", "tree4s1m8"], "default": "auto"}]
                    }
                },
                "input_order": {
                    "required": ["clip", "prompt", "max_length", "sampling_mode"],
                    "optional": ["thinking", "use_default_template", "mtp"]
                }
            }
        });
        let oi: ObjectInfoMap = serde_json::from_value(oi_json).unwrap();
        let ui = json!({
            "nodes": [
                {
                    "id": 29,
                    "type": "TextGenerateV2",
                    "mode": 0,
                    "inputs": [{"name": "clip", "type": "CLIP", "link": null}],
                    "widgets_values": [
                        "describe the scene",
                        512,
                        "on",
                        0.7,
                        64,
                        0.95,
                        0.05,
                        1.05,
                        0.0,
                        4242,
                        "randomize",
                        false,
                        true,
                        "auto"
                    ]
                }
            ],
            "links": []
        });

        let (api, warnings) = convert_ui_to_api(&ui, &oi).unwrap();
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        let inputs = &api["29"]["inputs"];
        assert_eq!(inputs["prompt"], json!("describe the scene"));
        assert_eq!(inputs["max_length"], json!(512));
        assert_eq!(inputs["sampling_mode"], json!("on"));
        assert_eq!(inputs["sampling_mode.temperature"], json!(0.7));
        assert_eq!(inputs["sampling_mode.top_k"], json!(64));
        assert_eq!(inputs["sampling_mode.seed"], json!(4242));
        assert_eq!(inputs["thinking"], json!(false));
        assert_eq!(inputs["use_default_template"], json!(true));
        assert_eq!(inputs["mtp"], json!("auto"));
    }

    #[test]
    fn inspect_traces_image_downstream_ports_through_reroute_and_extracts_file_choices() {
        let oi_json = json!({
            "LoadImage": {
                "input": { "required": { "image": [["img_a.png", "img_b.png"], {"image_upload": true}] } },
                "input_order": { "required": ["image"] }
            },
            "ImageBlendEdit": {
                "input": {
                    "required": {
                        "image1": ["IMAGE"],
                        "image2": ["IMAGE"]
                    }
                },
                "input_order": { "required": ["image1", "image2"] }
            }
        });
        let oi: ObjectInfoMap = serde_json::from_value(oi_json).unwrap();
        let ui = json!({
            "nodes": [
                {"id": 1, "type": "LoadImage", "title": "Ref 1", "widgets_values": ["img_a.png", "image"]},
                {"id": 2, "type": "LoadImage", "title": "Ref 2", "widgets_values": ["img_b.png", "image"]},
                {"id": 3, "type": "Reroute", "inputs": [{"name": "", "type": "IMAGE", "link": 10}]},
                {
                    "id": 15,
                    "type": "ImageBlendEdit",
                    "title": "Edit Target",
                    "inputs": [
                        {"name": "image1", "type": "IMAGE", "link": 11},
                        {"name": "image2", "type": "IMAGE", "link": 12}
                    ]
                }
            ],
            "links": [
                [10, 1, 0, 3, 0, "IMAGE"],
                [11, 3, 0, 15, 0, "IMAGE"],
                [12, 2, 0, 15, 1, "IMAGE"]
            ]
        });

        let insp = inspect_workflow(&ui, Some(&oi));
        assert_eq!(insp.image_nodes.len(), 2);
        assert_eq!(insp.image_nodes[0].available_files, vec!["img_a.png", "img_b.png"]);
        assert_eq!(insp.image_nodes[0].downstream_connections.len(), 1);
        assert_eq!(insp.image_nodes[0].downstream_connections[0].target_node_id, "15");
        assert_eq!(insp.image_nodes[0].downstream_connections[0].target_input_name, "image1");
        assert_eq!(insp.image_nodes[1].downstream_connections.len(), 1);
        assert_eq!(insp.image_nodes[1].downstream_connections[0].target_input_name, "image2");

        // Topological summaries: nodes 1 and 2 must appear before node 15.
        let pos1 = insp.node_summaries.iter().position(|n| n.node_id == "1").unwrap();
        let pos2 = insp.node_summaries.iter().position(|n| n.node_id == "2").unwrap();
        let pos15 = insp.node_summaries.iter().position(|n| n.node_id == "15").unwrap();
        assert!(pos1 < pos15 && pos2 < pos15);
    }

    #[test]
    fn apply_image_overrides_syncs_source_field_for_load_image_with_metadata() {
        let api = json!({
            "97": {
                "class_type": "LoadImageWithMetadataNode",
                "inputs": {
                    "source": "output",
                    "subfolder": "(all)",
                    "sort_by": "newest",
                    "image": "old_out.png"
                }
            }
        });
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "97:image".to_string(),
            ImageOverride {
                filename: "sub/new_in.jpg".to_string(),
                folder_type: Some("input".to_string()),
            },
        );
        let updated = apply_image_overrides_to_api_prompt(&api, &overrides).unwrap();
        assert_eq!(updated["97"]["inputs"]["image"], json!("sub/new_in.jpg"));
        assert_eq!(updated["97"]["inputs"]["source"], json!("input"));
    }
}