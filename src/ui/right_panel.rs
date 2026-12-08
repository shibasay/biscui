use std::collections::HashSet;

use eframe::egui;

use crate::app::{prompt_slot_key, ComfyPromptStudioApp};
use crate::media::{open_in_explorer, open_with_system_viewer};
use crate::models::SeedMode;

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

pub fn show_right_panel(app: &mut ComfyPromptStudioApp, ctx: &egui::Context, ui: &mut egui::Ui) {
    let total_h = ui.available_height();
    let editor_max_h = (total_h * 0.48).max(200.0);

    ui.heading("プロンプト編集 & ComfyUI 実行");

    // Collect currently active node IDs in the loaded workflow to warn about stale slots.
    let active_node_ids: HashSet<String> = app
        .current_inspection
        .as_ref()
        .map(|insp| {
            insp.node_summaries
                .iter()
                .map(|n| n.node_id.clone())
                .chain(insp.prompt_nodes.iter().map(|p| p.node_id.clone()))
                .collect()
        })
        .unwrap_or_default();
    let has_inspection = app.current_inspection.is_some();

    let mut remove_slot_req: Option<(String, String)> = None;

    egui::ScrollArea::vertical()
        .id_salt("right_prompt_editors_scroll")
        .max_height(editor_max_h)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let slots = app
                .current_workflow
                .as_ref()
                .map(|w| w.target_prompt_nodes.clone())
                .unwrap_or_default();

            if slots.is_empty() {
                ui.weak("ワークフローを選択し、左ペインの「対象ノード設定」から編集対象プロンプトノードを指定してください。");
            } else {
                for slot in &slots {
                    let key = prompt_slot_key(&slot.node_id, &slot.field_name);
                    let entry = app.current_prompt_values.entry(key).or_default();
                    let is_missing = has_inspection && !active_node_ids.contains(&slot.node_id);

                    ui.horizontal(|ui| {
                        ui.strong(format!("[{}] {}", slot.role.label(), slot.label));
                        ui.weak(format!(".{}", slot.field_name));
                        if is_missing {
                            ui.colored_label(
                                egui::Color32::from_rgb(235, 110, 110),
                                "(ワークフロー内に未検出)",
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("このプロンプト入力ノードを右ペインから外します")
                                .clicked()
                            {
                                remove_slot_req =
                                    Some((slot.node_id.clone(), slot.field_name.clone()));
                            }
                        });
                    });
                    ui.add(
                        egui::TextEdit::multiline(entry)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY)
                            .hint_text("English prompt for ComfyUI..."),
                    );
                    ui.add_space(4.0);
                }
            }
        });

    if let Some((nid, field)) = remove_slot_req {
        app.remove_target_prompt_node(&nid, &field);
    }

    // Seed & Save controls
    if let Some(ref mut wf) = app.current_workflow {
        let mut wf_dirty = false;
        ui.horizontal_wrapped(|ui| {
            ui.label("Seed:");
            let prev_mode = wf.seed_mode;
            egui::ComboBox::from_id_salt("right_seed_mode")
                .width(96.0)
                .selected_text(match wf.seed_mode {
                    SeedMode::Randomize => "ランダム",
                    SeedMode::Fixed => "固定",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut wf.seed_mode, SeedMode::Randomize, "ランダム");
                    ui.selectable_value(&mut wf.seed_mode, SeedMode::Fixed, "固定");
                });
            if wf.seed_mode != prev_mode {
                wf_dirty = true;
            }
            if wf.seed_mode == SeedMode::Fixed {
                let mut seed_i64 = wf.fixed_seed as i64;
                if ui
                    .add(egui::DragValue::new(&mut seed_i64).range(0..=i64::MAX))
                    .changed()
                {
                    wf.fixed_seed = seed_i64.max(0) as u64;
                    wf_dirty = true;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("💾 DB に保存").clicked() {
                    app.save_dialog_open = !app.save_dialog_open;
                }
            });
        });
        if wf_dirty {
            app.persist_current_workflow();
        }
    }

    // Inline Save-to-DB form
    if app.save_dialog_open {
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.strong("現在のプロンプトをこのワークフローに保存");
                let input_w = (ui.available_width() - 88.0).clamp(120.0, 420.0);
                egui::Grid::new("right_save_prompt_grid")
                    .num_columns(2)
                    .spacing([6.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("タイトル:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.save_title)
                                .hint_text("例: 夕暮れポートレート v2")
                                .desired_width(input_w),
                        );
                        ui.end_row();

                        ui.label("日本語メモ:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.save_memo_ja)
                                .hint_text("意図や良かった点など")
                                .desired_width(input_w),
                        );
                        ui.end_row();

                        ui.label("タグ:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.save_tags_csv)
                                .hint_text("カンマ区切り (例: sunset, portrait)")
                                .desired_width(input_w),
                        );
                        ui.end_row();
                    });
                ui.horizontal(|ui| {
                    if ui.button("保存する").clicked() {
                        app.save_current_prompt_to_db();
                    }
                    if ui.button("キャンセル").clicked() {
                        app.save_dialog_open = false;
                    }
                });
            });
    }

    ui.add_space(4.0);

    // Run (Queue) & Interrupt buttons + Progress
    ui.horizontal(|ui| {
        let is_busy = app.has_active_or_queued_jobs();
        let can_run = app.current_workflow.is_some();
        let run_label = if is_busy {
            format!("▶ キューに追加 (残{})", app.queued_display_count())
        } else {
            "▶ ComfyUI で実行".to_string()
        };
        let run_btn = egui::Button::new(
            egui::RichText::new(run_label)
                .strong()
                .color(egui::Color32::WHITE),
        )
        .fill(egui::Color32::from_rgb(46, 125, 86));

        let hover = if app.settings.auto_unload_llm_before_comfy {
            "現在のプロンプト・選択画像で ComfyUI のキューへ投入します（初回は LLM を自動アンロード／実行中でも追加投入可能）"
        } else {
            "現在のプロンプト・選択画像で ComfyUI のキューへ投入します（実行中でも追加投入可能）"
        };
        if ui.add_enabled(can_run, run_btn).on_hover_text(hover).clicked() {
            app.run_comfy_workflow(ctx);
        }

        if ui
            .add_enabled(is_busy, egui::Button::new("■ 中断"))
            .on_hover_text("現在実行中の ComfyUI ジョブを中断します (/interrupt)")
            .clicked()
        {
            app.interrupt_comfy(ctx);
        }

        ui.label(&app.execution_status);
    });

    if let Some((val, max)) = app.execution_progress {
        if max > 0 {
            let frac = (val as f32 / max as f32).clamp(0.0, 1.0);
            let node_text = app
                .execution_node
                .as_deref()
                .map(|n| format!("Node {} — {}/{}", n, val, max))
                .unwrap_or_else(|| format!("{}/{}", val, max));
            ui.add(egui::ProgressBar::new(frac).text(node_text).animate(true));
        }
    }

    ui.separator();

    // ========================================================================
    // Single Result Preview (Image / Animated GIF-WebP / Video)
    // ========================================================================
    ui.horizontal(|ui| {
        ui.heading("最新結果プレビュー");
        if let Some(m) = app.result_player.media() {
            let kind = if m.is_video {
                "動画"
            } else if m.is_animated() {
                "アニメ"
            } else {
                "静止画"
            };
            ui.weak(format!("[{}] {}", kind, m.label));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let cache_label = format!(
                "🗑 キャッシュ削除 ({}件 / {})",
                app.preview_cache_files,
                format_bytes(app.preview_cache_bytes)
            );
            if ui
                .add_enabled(app.preview_cache_files > 0, egui::Button::new(cache_label).small())
                .on_hover_text("ホーム配下に保存された一時プレビューキャッシュを削除します")
                .clicked()
            {
                app.clear_preview_cache();
            }
        });
    });

    let has_media = app.result_player.media().is_some();
    if !has_media {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            ui.weak("ComfyUI を実行すると、最新の出力結果 1 件がここにプレビュー表示されます。");
            ui.weak("（静止画・アニメーション画像・動画に対応／古いキャッシュは自動整理）");
        });
        return;
    }

    let is_animated = app
        .result_player
        .media()
        .map(|m| m.is_animated())
        .unwrap_or(false);
    let frame_count = app
        .result_player
        .media()
        .map(|m| m.frame_count())
        .unwrap_or(0);
    let local_path = app
        .result_player
        .media()
        .and_then(|m| m.local_path.clone());

    let controls_h = if is_animated { 68.0 } else { 34.0 };
    let preview_h = (ui.available_height() - controls_h).max(120.0);
    let preview_w = (ui.available_width() - 4.0).max(120.0);

    // Fixed letterbox frame so switching previews or resizing never jitters controls below.
    let (box_rect, _) =
        ui.allocate_exact_size(egui::vec2(preview_w, preview_h), egui::Sense::hover());
    let painter = ui.painter_at(box_rect);
    painter.rect_filled(box_rect, 4.0, egui::Color32::from_rgb(24, 24, 28));
    painter.rect_stroke(
        box_rect,
        4.0,
        egui::Stroke::new(1.0, egui::Color32::from_gray(55)),
        egui::StrokeKind::Inside,
    );
    if let Some(tex) = app.result_player.update_and_texture(ctx) {
        let ts = tex.size_vec2();
        if ts.x > 0.0 && ts.y > 0.0 {
            let max_w = (preview_w - 8.0).max(16.0);
            let max_h = (preview_h - 8.0).max(16.0);
            let scale = (max_w / ts.x).min(max_h / ts.y).min(1.0);
            let img_rect = egui::Rect::from_center_size(box_rect.center(), ts * scale);
            painter.image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
    }

    // Video / animation playback controls
    if is_animated && frame_count > 1 {
        ui.horizontal(|ui| {
            let play_label = if app.result_player.playing { "⏸" } else { "▶" };
            if ui.button(play_label).clicked() {
                app.result_player.playing = !app.result_player.playing;
            }
            if ui.small_button("◀").on_hover_text("前フレーム").clicked() {
                app.result_player.step_frame(-1);
            }
            if ui.small_button("▶|").on_hover_text("次フレーム").clicked() {
                app.result_player.step_frame(1);
            }
            let mut idx = app.result_player.current_frame_index();
            let slider = egui::Slider::new(&mut idx, 0..=(frame_count - 1))
                .show_value(false)
                .trailing_fill(true);
            if ui.add(slider).changed() {
                app.result_player.seek(idx);
            }
            ui.small(format!("{}/{}", idx + 1, frame_count));
            ui.checkbox(&mut app.result_player.looping, "ループ");
        });
    }

    // External viewer & folder shortcuts
    ui.horizontal_wrapped(|ui| {
        if let Some(ref p) = local_path {
            if ui
                .small_button("既定ビューアで開く")
                .on_hover_text("ローカルに保存した最新プレビューを Windows 既定のアプリで開きます")
                .clicked()
            {
                if let Err(e) = open_with_system_viewer(p) {
                    app.set_error(e.to_string());
                }
            }
            if ui.small_button("キャッシュフォルダを開く").clicked() {
                if let Err(e) = open_in_explorer(p) {
                    app.set_error(e.to_string());
                }
            }
        }
        if !app.settings.comfy_output_dir_hint.trim().is_empty() {
            let out_dir = std::path::PathBuf::from(app.settings.comfy_output_dir_hint.trim());
            if ui.small_button("ComfyUI 出力フォルダ").clicked() {
                if let Err(e) = open_in_explorer(&out_dir) {
                    app.set_error(e.to_string());
                }
            }
        }
    });
}
