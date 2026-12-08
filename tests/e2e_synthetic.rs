//! End-to-end synthetic workflow integration test.
//!
//! Uses ONLY synthetic sample workflow JSON fixtures, synthetic PNG images,
//! and ephemeral local mock HTTP servers bound to `127.0.0.1:0`.
//! Never reads any real ComfyUI workflow files or contacts live services.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use comfyui_prompt_studio::comfy::client::ComfyClient;
use comfyui_prompt_studio::comfy::converter::{
    apply_overrides_to_api_prompt, convert_ui_to_api, inspect_workflow,
};
use comfyui_prompt_studio::db::AppDb;
use comfyui_prompt_studio::llm::client::{
    LlmChatRequest, LlmClient, LlmImageAttachment, LlmStreamEvent,
};
use comfyui_prompt_studio::llm::parser::extract_prompt_blocks;
use comfyui_prompt_studio::media::{decode_media_bytes, guess_image_mime};
use comfyui_prompt_studio::models::{AppSettings, ChatRole, LlmEngineKind, PromptSlotRole, SeedMode};
use image::{ImageBuffer, Rgba};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

fn make_synthetic_png(r: u8, g: u8, b: u8) -> Vec<u8> {
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_fn(8, 8, |_x, _y| Rgba([r, g, b, 255]));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn synthetic_sample_ui_workflow() -> serde_json::Value {
    json!({
        "last_node_id": 8,
        "last_link_id": 6,
        "nodes": [
            {
                "id": 1,
                "type": "CheckpointLoaderSimple",
                "mode": 0,
                "widgets_values": ["sample_model.safetensors"]
            },
            {
                "id": 2,
                "type": "LoadImage",
                "title": "Input Reference Image",
                "mode": 0,
                "widgets_values": ["synthetic_ref.png", "image"]
            },
            {
                "id": 3,
                "type": "CLIPTextEncode",
                "title": "Positive Prompt",
                "mode": 0,
                "inputs": [{"name": "clip", "type": "CLIP", "link": 1}],
                "widgets_values": ["initial placeholder prompt"]
            },
            {
                "id": 4,
                "type": "CLIPTextEncode",
                "title": "Negative Prompt",
                "mode": 0,
                "inputs": [{"name": "clip", "type": "CLIP", "link": 2}],
                "widgets_values": ["ugly, blurry"]
            },
            {
                "id": 5,
                "type": "KSampler",
                "mode": 0,
                "inputs": [
                    {"name": "model", "type": "MODEL", "link": 3},
                    {"name": "positive", "type": "CONDITIONING", "link": 4},
                    {"name": "negative", "type": "CONDITIONING", "link": 5}
                ],
                "widgets_values": [1001, "randomize", 20, 7.0, "euler", "normal", 1.0]
            },
            {
                "id": 6,
                "type": "SaveImage",
                "mode": 0,
                "inputs": [{"name": "images", "type": "IMAGE", "link": 6}],
                "widgets_values": ["sample_out"]
            }
        ],
        "links": [
            [1, 1, 1, 3, 0, "CLIP"],
            [2, 1, 1, 4, 0, "CLIP"],
            [3, 1, 0, 5, 0, "MODEL"],
            [4, 3, 0, 5, 1, "CONDITIONING"],
            [5, 4, 0, 5, 2, "CONDITIONING"],
            [6, 5, 0, 6, 0, "IMAGE"]
        ]
    })
}

fn synthetic_object_info() -> serde_json::Value {
    json!({
        "CheckpointLoaderSimple": {
            "input": { "required": { "ckpt_name": [["sample_model.safetensors"], {}] } },
            "input_order": { "required": ["ckpt_name"] }
        },
        "LoadImage": {
            "input": { "required": { "image": [["synthetic_ref.png"], {"image_upload": true}] } },
            "input_order": { "required": ["image"] }
        },
        "CLIPTextEncode": {
            "input": {
                "required": {
                    "text": ["STRING", {"multiline": true}],
                    "clip": ["CLIP"]
                }
            },
            "input_order": { "required": ["text", "clip"] }
        },
        "KSampler": {
            "input": {
                "required": {
                    "model": ["MODEL"],
                    "seed": ["INT", {"default": 0, "control_after_generate": true}],
                    "steps": ["INT", {"default": 20}],
                    "cfg": ["FLOAT", {"default": 7.0}],
                    "sampler_name": [["euler", "dpmpp_2m"], {}],
                    "scheduler": [["normal", "karras"], {}],
                    "positive": ["CONDITIONING"],
                    "negative": ["CONDITIONING"],
                    "denoise": ["FLOAT", {"default": 1.0}]
                }
            },
            "input_order": {
                "required": ["model", "seed", "steps", "cfg", "sampler_name", "scheduler", "positive", "negative", "denoise"]
            }
        },
        "SaveImage": {
            "input": {
                "required": {
                    "images": ["IMAGE"],
                    "filename_prefix": ["STRING", {"default": "ComfyUI"}]
                }
            },
            "input_order": { "required": ["images", "filename_prefix"] }
        }
    })
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end;
    let content_len;
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(idx) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            head_end = idx + 4;
            let headers = String::from_utf8_lossy(&buf[..idx]);
            content_len = headers
                .lines()
                .find_map(|l| {
                    let lower = l.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            break;
        }
    }
    while buf.len() < head_end + content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let header_str = String::from_utf8_lossy(&buf[..head_end - 4]).to_string();
    let mut first = header_str.lines().next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let body_end = (head_end + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[head_end..body_end]).to_string();
    Some((method, path, body))
}

fn http_response(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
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

#[tokio::test]
async fn end_to_end_synthetic_workflow_llm_unload_comfy_and_db() {
    let ref_png = make_synthetic_png(30, 120, 220);
    let out_png = make_synthetic_png(220, 140, 40);

    // 1) Ephemeral Mock ComfyUI Server
    let comfy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let comfy_addr = comfy_listener.local_addr().unwrap();
    let submitted_prompt_body = Arc::new(Mutex::new(None::<serde_json::Value>));
    let comfy_freed = Arc::new(Mutex::new(false));

    {
        let ref_png = ref_png.clone();
        let out_png = out_png.clone();
        let submitted_prompt_body = submitted_prompt_body.clone();
        let comfy_freed = comfy_freed.clone();
        tokio::spawn(async move {
            let wf_bytes = serde_json::to_vec(&synthetic_sample_ui_workflow()).unwrap();
            let oi_bytes = serde_json::to_vec(&synthetic_object_info()).unwrap();
            while let Ok((mut stream, _)) = comfy_listener.accept().await {
                let ref_png = ref_png.clone();
                let out_png = out_png.clone();
                let wf_bytes = wf_bytes.clone();
                let oi_bytes = oi_bytes.clone();
                let submitted_prompt_body = submitted_prompt_body.clone();
                let comfy_freed = comfy_freed.clone();
                tokio::spawn(async move {
                    let Some((_method, path, body)) = read_http_request(&mut stream).await else {
                        return;
                    };
                    let resp = match path.as_str() {
                        "/system_stats" => http_response(200, "application/json", b"{}"),
                        p if p.starts_with("/userdata?dir=workflows") => http_response(
                            200,
                            "application/json",
                            br#"[{"path":"sample_i2i.json","size":1234,"modified":1.0}]"#,
                        ),
                        "/userdata/workflows%2Fsample_i2i.json" => {
                            http_response(200, "application/json", &wf_bytes)
                        }
                        "/object_info" => http_response(200, "application/json", &oi_bytes),
                        p if p.starts_with("/view?") && p.contains("type=input") => {
                            http_response(200, "image/png", &ref_png)
                        }
                        p if p.starts_with("/view?") && p.contains("type=output") => {
                            http_response(200, "image/png", &out_png)
                        }
                        "/prompt" => {
                            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                            *submitted_prompt_body.lock().unwrap() = Some(parsed);
                            http_response(
                                200,
                                "application/json",
                                br#"{"prompt_id":"job-001","number":1}"#,
                            )
                        }
                        "/history/job-001" => http_response(
                            200,
                            "application/json",
                            br#"{"job-001":{"outputs":{"6":{"images":[{"filename":"sample_out_00001_.png","subfolder":"","type":"output"}]}}}}"#,
                        ),
                        "/free" => {
                            *comfy_freed.lock().unwrap() = true;
                            http_response(200, "application/json", b"{}")
                        }
                        _ => http_response(404, "text/plain", b"not found"),
                    };
                    let _ = stream.write_all(&resp).await;
                });
            }
        });
    }

    // 2) Ephemeral Mock Strata LLM Server
    let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    let saw_vision_image = Arc::new(Mutex::new(false));
    let saw_strata_unload = Arc::new(Mutex::new(false));

    {
        let saw_vision_image = saw_vision_image.clone();
        let saw_strata_unload = saw_strata_unload.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = llm_listener.accept().await {
                let saw_vision_image = saw_vision_image.clone();
                let saw_strata_unload = saw_strata_unload.clone();
                tokio::spawn(async move {
                    let Some((_method, path, body)) = read_http_request(&mut stream).await else {
                        return;
                    };
                    let resp = match path.as_str() {
                        "/v1/models" => http_response(
                            200,
                            "application/json",
                            br#"{"data":[{"id":"qwen4-local-test"}]}"#,
                        ),
                        "/v1/chat/completions" => {
                            if body.contains("data:image/png;base64,") {
                                *saw_vision_image.lock().unwrap() = true;
                            }
                            let sse = concat!(
                                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"夕暮れの構図を考えます\"}}]}\n\n",
                                "data: {\"choices\":[{\"delta\":{\"content\":\"提案です:\\n```prompt\\ngolden hour sunset portrait, wind in hair, cinematic lighting\\n```\\n```negative\\nlowres, watermark\\n```\"}}]}\n\n",
                                "data: [DONE]\n\n"
                            );
                            http_response(200, "text/event-stream", sse.as_bytes())
                        }
                        "/unload?wait=1" => {
                            *saw_strata_unload.lock().unwrap() = true;
                            http_response(200, "application/json", br#"{"status":"unloaded"}"#)
                        }
                        _ => http_response(404, "text/plain", b"not found"),
                    };
                    let _ = stream.write_all(&resp).await;
                });
            }
        });
    }

    // 3) Run the full application pipeline
    let comfy = ComfyClient::new(format!("http://{}", comfy_addr));
    let llm = LlmClient::new();
    let db = AppDb::open_in_memory().unwrap();

    comfy.check_connection().await.unwrap();
    let workflows = comfy.list_workflows().await.unwrap();
    assert_eq!(workflows.len(), 1);
    let wf_path = &workflows[0].path;
    let wf_record = db.get_or_create_workflow(wf_path).unwrap();

    let raw_wf = comfy.get_workflow_json(wf_path).await.unwrap();
    let object_info = comfy.get_object_info().await.unwrap();
    let inspection = inspect_workflow(&raw_wf, Some(&object_info));
    assert_eq!(inspection.image_nodes.len(), 1);
    assert_eq!(inspection.prompt_nodes.len(), 2);
    assert_eq!(
        inspection
            .prompt_nodes
            .iter()
            .filter(|n| n.suggested_role == PromptSlotRole::Negative)
            .count(),
        1
    );

    // Fetch & decode reference image from LoadImage
    let ref_bytes = comfy
        .get_view_bytes(&inspection.image_nodes[0].current_filename, "", "input")
        .await
        .unwrap();
    let mime = guess_image_mime(&inspection.image_nodes[0].current_filename, &ref_bytes);
    assert_eq!(mime, "image/png");
    let decoded_ref = decode_media_bytes("synthetic_ref.png".into(), &ref_bytes, false, None).unwrap();
    assert_eq!(decoded_ref.frames[0].width, 8);

    // Multi-turn chat with Strata (Vision ON)
    let mut settings = AppSettings::default();
    settings.llm_base_url = format!("http://{}/v1", llm_addr);
    settings.llm_engine = LlmEngineKind::Strata;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    llm.stream_chat(
        &settings,
        LlmChatRequest {
            system_prompt: wf_record.system_prompt.clone(),
            history: vec![],
            user_message: "夕暮れで髪がなびく感じの英語プロンプトにして".to_string(),
            images: vec![LlmImageAttachment {
                mime_type: mime,
                bytes: ref_bytes,
            }],
        },
        ev_tx,
        cancel_rx,
    )
    .await
    .unwrap();

    let mut reasoning = String::new();
    let mut content = String::new();
    while let Some(ev) = ev_rx.recv().await {
        match ev {
            LlmStreamEvent::ReasoningDelta(d) => reasoning.push_str(&d),
            LlmStreamEvent::ContentDelta(d) => content.push_str(&d),
            LlmStreamEvent::Done => break,
            LlmStreamEvent::Error(e) => panic!("unexpected LLM error: {}", e),
        }
    }
    assert!(*saw_vision_image.lock().unwrap());
    assert!(reasoning.contains("夕暮れ"));
    let extracted = extract_prompt_blocks(&content);
    assert_eq!(
        extracted.positive.as_deref(),
        Some("golden hour sunset portrait, wind in hair, cinematic lighting")
    );
    assert_eq!(extracted.negative.as_deref(), Some("lowres, watermark"));

    // Persist chat & saved prompt in SQLite
    db.append_chat_message(wf_record.id, ChatRole::Assistant, &content, &reasoning, false)
        .unwrap();
    let mut overrides = BTreeMap::new();
    overrides.insert("3:text".to_string(), extracted.positive.unwrap());
    overrides.insert("4:text".to_string(), extracted.negative.unwrap());
    db.save_prompt(
        wf_record.id,
        "夕暮れポートレート",
        &overrides,
        "髪がなびく夕暮れ案",
        &["sunset".into(), "portrait".into()],
        None,
    )
    .unwrap();
    let found = db.list_saved_prompts(wf_record.id, "sunset", false).unwrap();
    assert_eq!(found.len(), 1);

    // Unload Strata before ComfyUI run
    let unload_msg = llm.unload_model(&settings).await.unwrap();
    assert!(unload_msg.contains("/unload?wait=1"));
    assert!(*saw_strata_unload.lock().unwrap());

    // Convert UI workflow -> API format, inject prompts & fixed seed, submit
    let (api_graph, warnings) = convert_ui_to_api(&raw_wf, &object_info).unwrap();
    assert!(warnings.is_empty(), "warnings: {warnings:?}");
    let final_api =
        apply_overrides_to_api_prompt(&api_graph, &overrides, SeedMode::Fixed, 99999).unwrap();
    let submit = comfy.queue_prompt(&final_api, "test-client").await.unwrap();
    assert_eq!(submit.prompt_id, "job-001");

    let sent = submitted_prompt_body.lock().unwrap().clone().unwrap();
    assert_eq!(
        sent["prompt"]["3"]["inputs"]["text"],
        json!("golden hour sunset portrait, wind in hair, cinematic lighting")
    );
    assert_eq!(sent["prompt"]["4"]["inputs"]["text"], json!("lowres, watermark"));
    assert_eq!(sent["prompt"]["5"]["inputs"]["seed"], json!(99999));

    // Fetch output from history & decode single preview image
    let outputs = comfy.get_history_outputs("job-001").await.unwrap();
    assert_eq!(outputs.len(), 1);
    let out_bytes = comfy
        .get_view_bytes(&outputs[0].filename, &outputs[0].subfolder, &outputs[0].folder_type)
        .await
        .unwrap();
    let decoded_out =
        decode_media_bytes(outputs[0].filename.clone(), &out_bytes, outputs[0].is_video, None)
            .unwrap();
    assert_eq!(decoded_out.frames[0].width, 8);

    // Free ComfyUI VRAM
    comfy.free_memory(true, true).await.unwrap();
    assert!(*comfy_freed.lock().unwrap());
}
