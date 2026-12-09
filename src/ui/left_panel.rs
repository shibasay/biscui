use std::collections::{HashMap, HashSet};

use eframe::egui;

use crate::app::{prompt_slot_key, ComfyPromptStudioApp};
use crate::comfy::types::WorkflowNodeSummary;
use crate::models::{PromptSlotRole, TargetPromptNode};

pub fn show_left_panel(app: &mut ComfyPromptStudioApp, ctx: &egui::Context, ui: &mut egui::Ui) {
    // Capture a stable inner width with generous scrollbar/margin headroom BEFORE ScrollArea
    // so no child widget can ever push the SidePanel wider.
    let panel_inner_w = (ui.available_width() - 24.0).max(210.0);

    egui::ScrollArea::vertical()
        .id_salt("left_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(panel_inner_w);
            ui.set_max_width(panel_inner_w);
            // ================================================================
            // 1. Reference Images Preview (Multiple nodes, connections, file list)
            // ================================================================
            ui.horizontal(|ui| {
                ui.heading(format!("参照画像 ({})", app.ref_image_slots.len()));
                if !app.ref_image_slots.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("全再読込")
                            .on_hover_text("すべての画像入力ノードの参照画像を再読み込みします")
                            .clicked()
                        {
                            let list: Vec<(String, String, String)> = app
                                .ref_image_slots
                                .iter()
                                .map(|s| {
                                    (s.node_id.clone(), s.filename.clone(), s.folder_type.clone())
                                })
                                .collect();
                            for (nid, fname, ftype) in list {
                                app.load_reference_image_slot(nid, fname, ftype, ctx);
                            }
                        }
                    });
                }
            });

            if app.ref_image_slots.is_empty() {
                ui.weak("画像入力ノードなし（またはワークフロー未選択）");
            } else {
                let mut reload_req: Option<(String, String, String)> = None;
                let mut select_list_req: Option<(String, String, String)> = None;
                let mut pick_file_req: Option<String> = None;
                let mut zoom_req: Option<String> = None;
                let mut height_drag_delta: f32 = 0.0;
                let mut height_commit = false;
                let mut height_reset = false;

                let slot_count = app.ref_image_slots.len();
                let default_preview_h: f32 = if slot_count == 1 { 184.0 } else { 132.0 };
                let preview_box_h: f32 = app
                    .settings
                    .ref_preview_height
                    .unwrap_or(default_preview_h)
                    .clamp(80.0, 520.0);
                let card_content_w = (panel_inner_w - 20.0).max(180.0);

                for (slot_idx, slot) in app.ref_image_slots.iter_mut().enumerate() {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(card_content_w);
                            ui.set_max_width(card_content_w);
                            // Row 1: Node title + status badge
                            ui.horizontal(|ui| {
                                let title_rt = if slot.bypassed {
                                    egui::RichText::new(format!("{} (#{})", slot.title, slot.node_id))
                                        .strong()
                                        .strikethrough()
                                        .color(egui::Color32::from_gray(140))
                                } else {
                                    egui::RichText::new(format!("{} (#{})", slot.title, slot.node_id))
                                        .strong()
                                };
                                ui.add(egui::Label::new(title_rt).truncate());

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if slot.bypassed {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(245, 180, 80),
                                                "[バイパス中]",
                                            )
                                            .on_hover_text(
                                                "ComfyUI 実行時にこの画像ノードをバイパスし、後続ノードへ送りません（LLM Vision にも添付されません）",
                                            );
                                        } else if slot.selected_from_comfy_list {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(130, 210, 160),
                                                "[実行反映]",
                                            )
                                            .on_hover_text(
                                                "このアプリで選択した画像を ComfyUI 実行時に上書き適用します",
                                            );
                                        }
                                    },
                                );
                            });

                            // Row 2: Bypass toggle button + LLM Vision checkbox
                            ui.horizontal(|ui| {
                                let bypass_label = if slot.bypassed {
                                    egui::RichText::new("⏸ バイパス中 (クリックで有効化)")
                                        .small()
                                        .color(egui::Color32::from_rgb(255, 200, 100))
                                } else {
                                    egui::RichText::new("⏸ バイパス").small()
                                };
                                if ui
                                    .selectable_label(slot.bypassed, bypass_label)
                                    .on_hover_text(
                                        "ON にすると ComfyUI のバイパスと同様にこの画像を後続ノードへ送らず実行します（例: 2枚目の画像を使わない場合）",
                                    )
                                    .clicked()
                                {
                                    slot.bypassed = !slot.bypassed;
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add_enabled(
                                            !slot.bypassed,
                                            egui::Checkbox::new(&mut slot.include_in_llm, "LLM送信"),
                                        )
                                        .on_hover_text(if slot.bypassed {
                                            "バイパス中のため LLM にも送信されません"
                                        } else {
                                            "中央ペインの Vision ON 時にこの画像を LLM へ添付します"
                                        });
                                    },
                                );
                            });

                            // Downstream connection ports (wrapped so long names never expand panel)
                            if !slot.downstream_connections.is_empty() {
                                let conn_text = slot
                                    .downstream_connections
                                    .iter()
                                    .map(|c| {
                                        format!(
                                            "{} (#{}) . {}",
                                            c.target_title, c.target_node_id, c.target_input_name
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" / ");
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("接続先: → {}", conn_text))
                                            .small()
                                            .color(egui::Color32::from_rgb(120, 200, 245)),
                                    )
                                    .wrap(),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new("接続先: （未接続またはバイパス中）")
                                        .small()
                                        .color(egui::Color32::from_gray(145)),
                                );
                            }

                            // Compute filtered candidate list for prev/next navigation & dropdown
                            let filter_q = slot.file_filter.trim().to_lowercase();
                            let filtered_files: Vec<String> = if filter_q.is_empty() {
                                slot.available_files.clone()
                            } else {
                                slot.available_files
                                    .iter()
                                    .filter(|f| f.to_lowercase().contains(&filter_q))
                                    .cloned()
                                    .collect()
                            };
                            let cur_pos = filtered_files.iter().position(|f| f == &slot.filename);
                            let can_cycle = !filtered_files.is_empty()
                                && (filtered_files.len() > 1 || cur_pos.is_none());

                            // Fixed-geometry letterbox preview row with left/right prev/next buttons.
                            // Height is ALWAYS `preview_box_h` (never collapses during loading or aspect changes)
                            // so arrow buttons and widgets below never jitter.
                            let nav_btn_w = 24.0_f32;
                            let show_nav = !slot.available_files.is_empty();
                            let gap = 6.0_f32;
                            let center_w = if show_nav {
                                (card_content_w - nav_btn_w * 2.0 - gap * 2.0 - 4.0).max(80.0)
                            } else {
                                (card_content_w - 4.0).max(80.0)
                            };

                            // Keep displaying the previous texture while loading the next image (no flicker).
                            let tex_info: Option<(egui::TextureId, [usize; 2], egui::Vec2)> =
                                slot.player.update_and_texture(ctx).map(|tex| {
                                    let sz = tex.size();
                                    let ts = tex.size_vec2();
                                    let inner_max_w = (center_w - 6.0).max(16.0);
                                    let inner_max_h = (preview_box_h - 6.0).max(16.0);
                                    let scale = (inner_max_w / ts.x.max(1.0))
                                        .min(inner_max_h / ts.y.max(1.0))
                                        .min(1.0);
                                    (tex.id(), sz, ts * scale)
                                });

                            let btn_h = 48.0_f32.min((preview_box_h - 8.0).max(24.0));

                            ui.allocate_ui_with_layout(
                                egui::vec2(card_content_w, preview_box_h),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = gap;

                                    if show_nav {
                                        if ui
                                            .add_enabled(
                                                can_cycle,
                                                egui::Button::new("◀")
                                                    .min_size(egui::vec2(nav_btn_w, btn_h)),
                                            )
                                            .on_hover_text("前の画像へ切替 (フィルタ対象内)")
                                            .clicked()
                                        {
                                            let len = filtered_files.len();
                                            let prev_idx = match cur_pos {
                                                Some(i) => (i + len - 1) % len,
                                                None => len - 1,
                                            };
                                            select_list_req = Some((
                                                slot.node_id.clone(),
                                                filtered_files[prev_idx].clone(),
                                                slot.folder_type.clone(),
                                            ));
                                        }
                                    }

                                    // Fixed-size dark letterbox frame for the image
                                    let (box_rect, _box_resp) = ui.allocate_exact_size(
                                        egui::vec2(center_w, preview_box_h),
                                        egui::Sense::hover(),
                                    );
                                    let painter = ui.painter_at(box_rect);
                                    painter.rect_filled(
                                        box_rect,
                                        4.0,
                                        egui::Color32::from_rgb(24, 24, 28),
                                    );
                                    painter.rect_stroke(
                                        box_rect,
                                        4.0,
                                        egui::Stroke::new(1.0, egui::Color32::from_gray(55)),
                                        egui::StrokeKind::Inside,
                                    );

                                    if let Some((tex_id, _sz, draw_sz)) = tex_info {
                                        let img_rect = egui::Rect::from_center_size(
                                            box_rect.center(),
                                            draw_sz,
                                        );
                                        painter.image(
                                            tex_id,
                                            img_rect,
                                            egui::Rect::from_min_max(
                                                egui::pos2(0.0, 0.0),
                                                egui::pos2(1.0, 1.0),
                                            ),
                                            egui::Color32::WHITE,
                                        );
                                    } else if !slot.loading {
                                        let msg = if let Some(ref err) = slot.error {
                                            format!("読込失敗: {}", err)
                                        } else {
                                            "画像未設定".to_string()
                                        };
                                        let color = if slot.error.is_some() {
                                            egui::Color32::from_rgb(235, 110, 110)
                                        } else {
                                            egui::Color32::from_gray(150)
                                        };
                                        ui.scope_builder(
                                            egui::UiBuilder::new().max_rect(box_rect.shrink(6.0)),
                                            |ui| {
                                                ui.centered_and_justified(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(msg)
                                                                .small()
                                                                .color(color),
                                                        )
                                                        .wrap(),
                                                    );
                                                });
                                            },
                                        );
                                    }

                                    // Overlay subtle loading indicator in top-right corner without changing layout
                                    if slot.loading {
                                        let badge_rect = egui::Rect::from_min_size(
                                            egui::pos2(box_rect.right() - 24.0, box_rect.top() + 4.0),
                                            egui::vec2(20.0, 20.0),
                                        );
                                        ui.scope_builder(
                                            egui::UiBuilder::new().max_rect(badge_rect),
                                            |ui| {
                                                ui.spinner();
                                            },
                                        );
                                    }

                                    // Dim overlay when bypassed so it is unmistakable at a glance
                                    if slot.bypassed {
                                        painter.rect_filled(
                                            box_rect,
                                            4.0,
                                            egui::Color32::from_rgba_unmultiplied(18, 18, 24, 175),
                                        );
                                        painter.rect_stroke(
                                            box_rect,
                                            4.0,
                                            egui::Stroke::new(
                                                1.5,
                                                egui::Color32::from_rgb(230, 165, 65),
                                            ),
                                            egui::StrokeKind::Inside,
                                        );
                                        painter.text(
                                            box_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "バイパス中\n（後続ノードへ未送信）",
                                            egui::FontId::proportional(13.0),
                                            egui::Color32::from_rgb(255, 205, 115),
                                        );
                                    }

                                    if show_nav {
                                        if ui
                                            .add_enabled(
                                                can_cycle,
                                                egui::Button::new("▶")
                                                    .min_size(egui::vec2(nav_btn_w, btn_h)),
                                            )
                                            .on_hover_text("次の画像へ切替 (フィルタ対象内)")
                                            .clicked()
                                        {
                                            let len = filtered_files.len();
                                            let next_idx = match cur_pos {
                                                Some(i) => (i + 1) % len,
                                                None => 0,
                                            };
                                            select_list_req = Some((
                                                slot.node_id.clone(),
                                                filtered_files[next_idx].clone(),
                                                slot.folder_type.clone(),
                                            ));
                                        }
                                    }
                                },
                            );

                            // Vertical resize handle below the preview frame (shared height across cards)
                            let (handle_rect, handle_resp) = ui.allocate_exact_size(
                                egui::vec2(card_content_w, 8.0),
                                egui::Sense::click_and_drag(),
                            );
                            if handle_resp.hovered() || handle_resp.dragged() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                            }
                            let grip_color = if handle_resp.dragged() {
                                egui::Color32::from_rgb(130, 195, 250)
                            } else if handle_resp.hovered() {
                                egui::Color32::from_gray(155)
                            } else {
                                egui::Color32::from_gray(75)
                            };
                            let grip_rect = egui::Rect::from_center_size(
                                handle_rect.center(),
                                egui::vec2(44.0, 3.0),
                            );
                            ui.painter().rect_filled(grip_rect, 1.5, grip_color);
                            if handle_resp.dragged() {
                                // Divide by `(slot_idx + 1)` so the dragged handle stays 1:1 under the cursor
                                // even when resizing from the 2nd+ card in a shared-height stack.
                                height_drag_delta +=
                                    handle_resp.drag_delta().y / (slot_idx + 1) as f32;
                            }
                            if handle_resp.drag_stopped() {
                                height_commit = true;
                            }
                            if handle_resp.double_clicked() {
                                height_reset = true;
                            }
                            handle_resp.on_hover_text(format!(
                                "上下ドラッグでプレビュー高さを調整 (現在 {:.0}px / ダブルクリックで標準に戻す)",
                                preview_box_h
                            ));

                            // Fixed-height metadata, filter count, and zoom row
                            ui.horizontal(|ui| {
                                let count_part = if !slot.available_files.is_empty() {
                                    match cur_pos {
                                        Some(i) => format!("[{}/{}] ", i + 1, filtered_files.len()),
                                        None => format!("[0/{}] ", filtered_files.len()),
                                    }
                                } else {
                                    String::new()
                                };
                                let dim_part = tex_info
                                    .map(|(_, size, _)| {
                                        format!("{}x{} [{}]", size[0], size[1], slot.source_desc)
                                    })
                                    .unwrap_or_default();
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("{}{}", count_part, dim_part))
                                            .small()
                                            .color(egui::Color32::from_gray(160)),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if tex_info.is_some() && ui.small_button("拡大").clicked() {
                                            zoom_req = Some(slot.node_id.clone());
                                        }
                                    },
                                );
                            });

                            // Always-visible filter box (fixed geometry: clear button always occupies
                            // fixed width so typing never shifts or expands the panel)
                            if !slot.available_files.is_empty() {
                                let box_w = (card_content_w - 8.0).max(140.0);
                                let clear_btn_w = 24.0_f32;
                                let filter_w = (box_w - clear_btn_w - 14.0).max(80.0);
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut slot.file_filter)
                                            .hint_text(format!(
                                                "フィルタ ({}件中 {}件一致)...",
                                                slot.available_files.len(),
                                                filtered_files.len()
                                            ))
                                            .desired_width(filter_w),
                                    );
                                    if ui
                                        .add_enabled(
                                            !slot.file_filter.is_empty(),
                                            egui::Button::new("×")
                                                .min_size(egui::vec2(clear_btn_w, 20.0)),
                                        )
                                        .on_hover_text("フィルタをクリア")
                                        .clicked()
                                    {
                                        slot.file_filter.clear();
                                    }
                                });

                                let selected_display = if slot.filename.is_empty() {
                                    format!("ファイルを選択 ({}件)", filtered_files.len())
                                } else {
                                    slot.filename.clone()
                                };
                                egui::ComboBox::from_id_salt(format!(
                                    "ref_img_choices_{}",
                                    slot.node_id
                                ))
                                .width(box_w)
                                .height(340.0)
                                .truncate()
                                .selected_text(selected_display)
                                .show_ui(ui, |ui| {
                                    ui.set_max_width(box_w);
                                    let mut shown = 0usize;
                                    for cand in &filtered_files {
                                        let is_cur = slot.filename == *cand;
                                        if ui.selectable_label(is_cur, cand).clicked() {
                                            select_list_req = Some((
                                                slot.node_id.clone(),
                                                cand.clone(),
                                                slot.folder_type.clone(),
                                            ));
                                        }
                                        shown += 1;
                                        if shown >= 250 {
                                            ui.weak("（250件超: 上のフィルタ欄で絞り込んでください）");
                                            break;
                                        }
                                    }
                                    if shown == 0 {
                                        ui.weak("一致するファイルがありません");
                                    }
                                });
                            }

                            // Manual path / filename bar + direct local file picker
                            ui.horizontal(|ui| {
                                let manual_w = (card_content_w - 118.0).max(70.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut slot.filename)
                                        .hint_text("ファイル名 または ローカル画像パス...")
                                        .desired_width(manual_w),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    reload_req = Some((
                                        slot.node_id.clone(),
                                        slot.filename.clone(),
                                        slot.folder_type.clone(),
                                    ));
                                }
                                if ui.small_button("読込").clicked() {
                                    reload_req = Some((
                                        slot.node_id.clone(),
                                        slot.filename.clone(),
                                        slot.folder_type.clone(),
                                    ));
                                }
                                if ui
                                    .small_button("参照...")
                                    .on_hover_text(
                                        "ローカルPC上の画像ファイルを直接選んでプレビューします",
                                    )
                                    .clicked()
                                {
                                    pick_file_req = Some(slot.node_id.clone());
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                if let Some((nid, fname, ftype)) = select_list_req {
                    app.select_ref_image_from_list(nid, fname, ftype, ctx);
                }
                if let Some((nid, fname, ftype)) = reload_req {
                    app.load_reference_image_slot(nid, fname, ftype, ctx);
                }
                if let Some(nid) = pick_file_req {
                    app.pick_local_file_for_ref_slot(nid, ctx);
                }
                if let Some(nid) = zoom_req {
                    app.zoomed_ref_node_id = Some(nid);
                }
                if height_reset {
                    app.settings.ref_preview_height = None;
                    app.settings_draft.ref_preview_height = None;
                    let _ = app.db.save_settings(&app.settings);
                } else {
                    if height_drag_delta.abs() > 0.01 {
                        let updated = (preview_box_h + height_drag_delta).clamp(80.0, 520.0);
                        app.settings.ref_preview_height = Some(updated);
                        app.settings_draft.ref_preview_height = Some(updated);
                    }
                    if height_commit {
                        let _ = app.db.save_settings(&app.settings);
                    }
                }
            }

            ui.separator();

            // ================================================================
            // 2. Node Connection Map (Flow order + non-overlapping hover lines)
            // ================================================================
            let summaries = app
                .current_inspection
                .as_ref()
                .map(|i| i.node_summaries.clone())
                .unwrap_or_default();

            egui::CollapsingHeader::new(format!("ノード接続マップ ({} ノード)", summaries.len()))
                .default_open(false)
                .show(ui, |ui| {
                    if summaries.is_empty() {
                        ui.weak("ワークフローを選択すると接続構造が表示されます。");
                    } else {
                        draw_node_connection_map(app, ui, &summaries);
                    }
                });

            ui.separator();

            // ================================================================
            // 3. Target Prompt Nodes & Fallback API JSON Configuration
            // ================================================================
            egui::CollapsingHeader::new("対象ノード & API 変換設定")
                .default_open(false)
                .show(ui, |ui| {
                    let prompt_nodes = app
                        .current_inspection
                        .as_ref()
                        .map(|i| i.prompt_nodes.clone())
                        .unwrap_or_default();

                    if prompt_nodes.is_empty() {
                        ui.weak("テキスト入力ノード候補が見つかりませんでした。");
                    } else {
                        ui.small("右ペインで編集・注入するノードを選択:");
                        let mut changed = false;

                        for candidate in &prompt_nodes {
                            let key = prompt_slot_key(&candidate.node_id, &candidate.field_name);
                            let existing_idx = app.current_workflow.as_ref().and_then(|wf| {
                                wf.target_prompt_nodes.iter().position(|t| {
                                    t.node_id == candidate.node_id
                                        && t.field_name == candidate.field_name
                                })
                            });
                            let mut enabled = existing_idx.is_some();

                            ui.horizontal(|ui| {
                                let cb_label = format!(
                                    "{} (#{}.{})",
                                    candidate.title, candidate.node_id, candidate.field_name
                                );
                                if ui.checkbox(&mut enabled, cb_label).changed() {
                                    if let Some(ref mut wf) = app.current_workflow {
                                        if enabled {
                                            wf.target_prompt_nodes.push(TargetPromptNode {
                                                node_id: candidate.node_id.clone(),
                                                field_name: candidate.field_name.clone(),
                                                label: format!(
                                                    "{} (Node {})",
                                                    candidate.title, candidate.node_id
                                                ),
                                                role: candidate.suggested_role,
                                            });
                                            app.current_prompt_values
                                                .entry(key.clone())
                                                .or_insert_with(|| candidate.current_text.clone());
                                        } else if let Some(idx) = existing_idx {
                                            wf.target_prompt_nodes.remove(idx);
                                        }
                                        changed = true;
                                    }
                                }

                                if let Some(idx) = existing_idx {
                                    if let Some(ref mut wf) = app.current_workflow {
                                        if let Some(slot) = wf.target_prompt_nodes.get_mut(idx) {
                                            let prev_role = slot.role;
                                            egui::ComboBox::from_id_salt(format!(
                                                "role_{}_{}",
                                                candidate.node_id, candidate.field_name
                                            ))
                                            .width(78.0)
                                            .selected_text(slot.role.label())
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut slot.role,
                                                    PromptSlotRole::Positive,
                                                    "Positive",
                                                );
                                                ui.selectable_value(
                                                    &mut slot.role,
                                                    PromptSlotRole::Negative,
                                                    "Negative",
                                                );
                                                ui.selectable_value(
                                                    &mut slot.role,
                                                    PromptSlotRole::Other,
                                                    "Other",
                                                );
                                            });
                                            if slot.role != prev_role {
                                                changed = true;
                                            }
                                        }
                                    }
                                }
                            });

                            if !candidate.downstream_connections.is_empty() {
                                let dests = candidate
                                    .downstream_connections
                                    .iter()
                                    .map(|c| {
                                        format!("#{} ({}).{}", c.target_node_id, c.target_title, c.target_input_name)
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                ui.label(
                                    egui::RichText::new(format!("    → {}", dests))
                                        .small()
                                        .color(egui::Color32::from_gray(155)),
                                );
                            }
                        }

                        if changed {
                            app.persist_current_workflow();
                        }
                    }

                    ui.add_space(6.0);
                    ui.label("API 変換フォールバック:");
                    let has_fallback = app
                        .current_workflow
                        .as_ref()
                        .and_then(|w| w.fallback_api_json.as_ref())
                        .is_some();
                    if has_fallback {
                        ui.colored_label(
                            egui::Color32::from_rgb(130, 210, 160),
                            "紐付け済み API JSON を使用中",
                        );
                        if ui.small_button("フォールバック解除（自動変換に戻す）").clicked() {
                            if let Some(ref mut wf) = app.current_workflow {
                                wf.fallback_api_json = None;
                            }
                            app.persist_current_workflow();
                            app.set_info("自動 UI->API 変換に戻しました。");
                        }
                    } else {
                        ui.weak("標準: /object_info による自動 UI→API 変換");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .small_button("API JSON ファイル読込")
                            .on_hover_text(
                                "ComfyUI の Export (API) で保存した JSON をこのワークフローに紐付けます",
                            )
                            .clicked()
                        {
                            app.import_fallback_api_from_file();
                        }
                        if ui
                            .small_button("直近履歴から API 取得")
                            .on_hover_text(
                                "ComfyUI Web UI で直前に実行した /history から変換済み API グラフを取り込みます",
                            )
                            .clicked()
                        {
                            app.import_fallback_api_from_history(ctx);
                        }
                    });
                });

            ui.separator();

            // ================================================================
            // 4. Saved Prompts Library (SQLite per workflow)
            // ================================================================
            ui.heading("保存済みプロンプト (DB)");
            if app.current_workflow.is_none() {
                ui.weak("ワークフローを選択すると、そのワークフロー専用の保存済みプロンプトが表示されます。");
                return;
            }

            let mut filter_changed = false;
            ui.horizontal(|ui| {
                let search_w = (panel_inner_w - 44.0).max(100.0);
                let search = ui.add(
                    egui::TextEdit::singleline(&mut app.prompt_search_query)
                        .hint_text("検索 (タイトル・メモ・タグ・英語)...")
                        .desired_width(search_w),
                );
                if search.changed() {
                    filter_changed = true;
                }
                let fav_label = if app.prompt_favorites_only { "★" } else { "☆" };
                if ui
                    .selectable_label(app.prompt_favorites_only, fav_label)
                    .on_hover_text("お気に入りのみ表示")
                    .clicked()
                {
                    app.prompt_favorites_only = !app.prompt_favorites_only;
                    filter_changed = true;
                }
            });
            if filter_changed {
                app.reload_saved_prompts();
            }

            ui.add_space(4.0);

            if app.saved_prompts.is_empty() {
                ui.weak("保存済みプロンプトはありません。右ペインの「DB に保存」から登録できます。");
            } else {
                let items = app.saved_prompts.clone();
                let mut load_item = None;
                let mut toggle_fav_id = None;
                let mut delete_id = None;

                for item in &items {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let star = if item.is_favorite { "★" } else { "☆" };
                                if ui.small_button(star).clicked() {
                                    toggle_fav_id = Some(item.id);
                                }
                                ui.strong(&item.title);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("削除")
                                            .on_hover_text("このプロンプトを DB から削除")
                                            .clicked()
                                        {
                                            delete_id = Some(item.id);
                                        }
                                        if ui
                                            .small_button("読込")
                                            .on_hover_text("右ペインのプロンプト欄へ適用")
                                            .clicked()
                                        {
                                            load_item = Some(item.clone());
                                        }
                                    },
                                );
                            });

                            if !item.memo_ja.is_empty() {
                                ui.small(&item.memo_ja);
                            }
                            if !item.tags.is_empty() {
                                ui.weak(format!("タグ: {}", item.tags.join(", ")));
                            }
                            if let Some((_, first_text)) = item.prompts.iter().next() {
                                let preview: String = first_text.chars().take(90).collect();
                                let suffix = if first_text.chars().count() > 90 {
                                    "..."
                                } else {
                                    ""
                                };
                                ui.label(
                                    egui::RichText::new(format!("{}{}", preview, suffix))
                                        .small()
                                        .color(egui::Color32::from_gray(175)),
                                );
                            }
                        });
                    ui.add_space(4.0);
                }

                if let Some(item) = load_item {
                    app.load_saved_prompt(&item);
                }
                if let Some(id) = toggle_fav_id {
                    let _ = app.db.toggle_prompt_favorite(id);
                    app.reload_saved_prompts();
                }
                if let Some(id) = delete_id {
                    let _ = app.db.delete_saved_prompt(id);
                    app.reload_saved_prompts();
                    app.set_info("保存済みプロンプトを削除しました。");
                }
            }
        });
}

/// Renders a topologically sorted node list with a left connection gutter.
/// To prevent spaghetti overlaps, lines are drawn ONLY for the hovered (or click-pinned)
/// node: upstream incoming links in cyan, downstream outgoing links in amber, each on its own lane.
fn draw_node_connection_map(
    app: &mut ComfyPromptStudioApp,
    ui: &mut egui::Ui,
    summaries: &[WorkflowNodeSummary],
) {
    ui.horizontal_wrapped(|ui| {
        ui.small("ホバーまたはクリック固定で接続線を表示（");
        ui.colored_label(egui::Color32::from_rgb(90, 205, 225), "■上流");
        ui.colored_label(egui::Color32::from_rgb(245, 175, 75), "■下流");
        ui.small("）");
        if app.pinned_graph_node_id.is_some() && ui.small_button("固定解除").clicked() {
            app.pinned_graph_node_id = None;
        }
    });

    let gutter_w = 28.0_f32;
    let color_up = egui::Color32::from_rgb(90, 205, 225);
    let color_down = egui::Color32::from_rgb(245, 175, 75);
    let color_focus = egui::Color32::from_rgb(130, 170, 255);

    // Precompute previous-frame focus to color related rows smoothly.
    let active_focus = app.pinned_graph_node_id.clone();
    let mut active_upstreams: HashSet<String> = HashSet::new();
    let mut active_downstreams: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(ref fid) = active_focus {
        if let Some(s) = summaries.iter().find(|n| &n.node_id == fid) {
            for u in &s.upstream_node_ids {
                active_upstreams.insert(u.clone());
            }
            for d in &s.downstream {
                active_downstreams
                    .entry(d.target_node_id.clone())
                    .or_default()
                    .push(d.target_input_name.clone());
            }
        }
    }

    let mut row_rects: HashMap<String, egui::Rect> = HashMap::new();
    let mut hovered_id: Option<String> = None;
    let mut clicked_id: Option<String> = None;

    for node in summaries {
        let is_focus = active_focus.as_deref() == Some(node.node_id.as_str());
        let is_up = active_upstreams.contains(&node.node_id);
        let down_ports = active_downstreams.get(&node.node_id);

        let bg = if is_focus {
            egui::Color32::from_rgba_unmultiplied(80, 120, 210, 55)
        } else if is_up {
            egui::Color32::from_rgba_unmultiplied(70, 185, 205, 35)
        } else if down_ports.is_some() {
            egui::Color32::from_rgba_unmultiplied(235, 165, 65, 35)
        } else {
            egui::Color32::TRANSPARENT
        };

        let row_resp = ui.horizontal(|ui| {
            let (gutter_rect, _) =
                ui.allocate_exact_size(egui::vec2(gutter_w, 20.0), egui::Sense::hover());
            let mut card_resp = egui::Frame::NONE
                .fill(bg)
                .corner_radius(egui::CornerRadius::same(3))
                .inner_margin(egui::Margin::symmetric(4, 2))
                .show(ui, |ui| {
                    ui.set_width((ui.available_width()).max(80.0));
                    ui.horizontal(|ui| {
                        let badge = if node.is_image_node {
                            "🖼"
                        } else if node.is_prompt_node {
                            "📝"
                        } else {
                            "•"
                        };
                        ui.small(badge);
                        ui.label(
                            egui::RichText::new(format!("#{} {}", node.node_id, node.title))
                                .small()
                                .strong(),
                        );
                        if let Some(ports) = down_ports {
                            ui.colored_label(
                                color_down,
                                egui::RichText::new(format!(".{}", ports.join(", ."))).small(),
                            );
                        } else if !node.downstream.is_empty() {
                            let first = &node.downstream[0];
                            let extra = if node.downstream.len() > 1 {
                                format!(" +{}", node.downstream.len() - 1)
                            } else {
                                String::new()
                            };
                            ui.label(
                                egui::RichText::new(format!(
                                    "→ #{}.{}{}",
                                    first.target_node_id, first.target_input_name, extra
                                ))
                                .small()
                                .color(egui::Color32::from_gray(145)),
                            );
                        }
                    });
                })
                .response;

            card_resp = card_resp.interact(egui::Sense::click());
            let full_rect = gutter_rect.union(card_resp.rect);
            (gutter_rect, full_rect, card_resp)
        });

        let (gutter_rect, _full_rect, card_resp) = row_resp.inner;
        row_rects.insert(node.node_id.clone(), gutter_rect);

        if card_resp.hovered() {
            hovered_id = Some(node.node_id.clone());
        }
        if card_resp.clicked() {
            clicked_id = Some(node.node_id.clone());
        }
    }

    if let Some(cid) = clicked_id {
        if app.pinned_graph_node_id.as_deref() == Some(cid.as_str()) {
            app.pinned_graph_node_id = None;
        } else {
            app.pinned_graph_node_id = Some(cid);
        }
    }

    // Draw non-overlapping orthogonal connection lines in the left gutter for hovered or pinned node.
    let draw_focus = hovered_id.or_else(|| app.pinned_graph_node_id.clone());
    let painter = ui.painter();

    // Subtle anchor dots for all rows
    for (nid, rect) in &row_rects {
        let dot_pos = egui::pos2(rect.right() - 4.0, rect.center().y);
        let is_f = draw_focus.as_deref() == Some(nid.as_str());
        painter.circle_filled(
            dot_pos,
            if is_f { 3.2 } else { 1.8 },
            if is_f {
                color_focus
            } else {
                egui::Color32::from_gray(95)
            },
        );
    }

    if let Some(ref fid) = draw_focus {
        if let (Some(focus_node), Some(focus_rect)) = (
            summaries.iter().find(|n| &n.node_id == fid),
            row_rects.get(fid),
        ) {
            let mut lane_idx = 0usize;
            let anchor_x = focus_rect.right() - 4.0;
            let focus_y = focus_rect.center().y;

            // Upstream -> Focus (cyan)
            for up_id in &focus_node.upstream_node_ids {
                if let Some(up_rect) = row_rects.get(up_id) {
                    let lane_x = (anchor_x - 6.0 - (lane_idx as f32 * 4.5)).max(focus_rect.left() + 2.0);
                    lane_idx += 1;
                    let start_y = up_rect.center().y;
                    let stroke = egui::Stroke::new(1.6, color_up);
                    painter.line_segment([egui::pos2(anchor_x, start_y), egui::pos2(lane_x, start_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, start_y), egui::pos2(lane_x, focus_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, focus_y), egui::pos2(anchor_x, focus_y)], stroke);
                    painter.circle_filled(egui::pos2(anchor_x, start_y), 2.5, color_up);
                }
            }

            // Focus -> Downstream (amber)
            let mut seen_targets: HashSet<String> = HashSet::new();
            for edge in &focus_node.downstream {
                if !seen_targets.insert(edge.target_node_id.clone()) {
                    continue;
                }
                if let Some(dn_rect) = row_rects.get(&edge.target_node_id) {
                    let lane_x = (anchor_x - 6.0 - (lane_idx as f32 * 4.5)).max(focus_rect.left() + 2.0);
                    lane_idx += 1;
                    let end_y = dn_rect.center().y;
                    let stroke = egui::Stroke::new(1.6, color_down);
                    painter.line_segment([egui::pos2(anchor_x, focus_y), egui::pos2(lane_x, focus_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, focus_y), egui::pos2(lane_x, end_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, end_y), egui::pos2(anchor_x, end_y)], stroke);
                    painter.circle_filled(egui::pos2(anchor_x, end_y), 2.8, color_down);
                }
            }
        }
    }
}
