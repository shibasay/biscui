//! Single-item media preview decoder and player for egui.
//!
//! Supports static images (PNG/JPEG/WebP/BMP), animated GIF/WebP,
//! and videos (MP4/WebM via Windows Media Foundation with `ffmpeg` fallback).

pub mod video_mf;

use anyhow::{anyhow, Context, Result};
use eframe::egui;
use image::AnimationDecoder;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Instant;
use video_mf::{decode_video_file, downscale_rgba_if_needed, DecodedFrame};

const MAX_STATIC_PREVIEW_EDGE: usize = 2048;

/// Decoded single media asset ready to hand over to the UI thread.
#[derive(Debug, Clone)]
pub struct DecodedMedia {
    pub label: String,
    pub frames: Vec<DecodedFrame>,
    pub local_path: Option<PathBuf>,
    pub is_video: bool,
}

impl DecodedMedia {
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    pub fn total_duration_ms(&self) -> u64 {
        self.frames.iter().map(|f| f.duration_ms as u64).sum()
    }
}

/// Detect MIME type from filename or magic bytes (for Vision LLM attachment).
pub fn guess_image_mime(filename: &str, bytes: &[u8]) -> String {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return "image/png".to_string();
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".to_string();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp".to_string();
    }
    let lower = filename.to_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg".to_string()
    } else if lower.ends_with(".webp") {
        "image/webp".to_string()
    } else if lower.ends_with(".gif") {
        "image/gif".to_string()
    } else {
        "image/png".to_string()
    }
}

/// Decode raw media bytes into a [`DecodedMedia`].
/// If `is_video` is true, writes bytes to `cache_path` (when provided) and decodes via Media Foundation / ffmpeg.
pub fn decode_media_bytes(
    label: String,
    bytes: &[u8],
    is_video: bool,
    local_path: Option<PathBuf>,
) -> Result<DecodedMedia> {
    if is_video {
        let video_path = if let Some(ref p) = local_path {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(p, bytes)
                .with_context(|| format!("Failed to save temporary preview video to {:?}", p))?;
            p.clone()
        } else {
            let tmp = std::env::temp_dir().join(format!("comfy_preview_{}.mp4", uuid::Uuid::new_v4()));
            std::fs::write(&tmp, bytes)?;
            tmp
        };
        let frames = decode_video_file(&video_path)?;
        if frames.is_empty() {
            return Err(anyhow!("動画からフレームを読み込めませんでした"));
        }
        return Ok(DecodedMedia {
            label,
            frames,
            local_path: Some(video_path),
            is_video: true,
        });
    }

    // Persist static/animated image to local cache path if provided so "Open in external viewer" works.
    if let Some(ref p) = local_path {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, bytes);
    }

    // Try animated GIF
    let lower = label.to_lowercase();
    if lower.ends_with(".gif") || bytes.starts_with(b"GIF8") {
        if let Ok(decoder) = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)) {
            if let Ok(raw_frames) = decoder.into_frames().collect_frames() {
                if !raw_frames.is_empty() {
                    let frames = raw_frames
                        .into_iter()
                        .take(360)
                        .map(|f| {
                            let (num, den) = f.delay().numer_denom_ms();
                            let dur = if den > 0 { (num / den).max(20) } else { 80 };
                            let rgba_img = f.into_buffer();
                            let (w, h, rgba) = downscale_rgba_if_needed(
                                rgba_img.width() as usize,
                                rgba_img.height() as usize,
                                rgba_img.into_raw(),
                                MAX_STATIC_PREVIEW_EDGE,
                            );
                            DecodedFrame {
                                width: w,
                                height: h,
                                rgba,
                                duration_ms: dur,
                            }
                        })
                        .collect();
                    return Ok(DecodedMedia {
                        label,
                        frames,
                        local_path,
                        is_video: false,
                    });
                }
            }
        }
    }

    // Try animated WebP
    if lower.ends_with(".webp")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
    {
        if let Ok(decoder) = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)) {
            if decoder.has_animation() {
                if let Ok(raw_frames) = decoder.into_frames().collect_frames() {
                    if !raw_frames.is_empty() {
                        let frames = raw_frames
                            .into_iter()
                            .take(360)
                            .map(|f| {
                                let (num, den) = f.delay().numer_denom_ms();
                                let dur = if den > 0 { (num / den).max(20) } else { 60 };
                                let rgba_img = f.into_buffer();
                                let (w, h, rgba) = downscale_rgba_if_needed(
                                    rgba_img.width() as usize,
                                    rgba_img.height() as usize,
                                    rgba_img.into_raw(),
                                    MAX_STATIC_PREVIEW_EDGE,
                                );
                                DecodedFrame {
                                    width: w,
                                    height: h,
                                    rgba,
                                    duration_ms: dur,
                                }
                            })
                            .collect();
                        return Ok(DecodedMedia {
                            label,
                            frames,
                            local_path,
                            is_video: false,
                        });
                    }
                }
            }
        }
    }

    // Standard static image
    let dyn_img = image::load_from_memory(bytes).context("画像デコードに失敗しました")?;
    let rgba_img = dyn_img.to_rgba8();
    let (w, h, rgba) = downscale_rgba_if_needed(
        rgba_img.width() as usize,
        rgba_img.height() as usize,
        rgba_img.into_raw(),
        MAX_STATIC_PREVIEW_EDGE,
    );
    Ok(DecodedMedia {
        label,
        frames: vec![DecodedFrame {
            width: w,
            height: h,
            rgba,
            duration_ms: 0,
        }],
        local_path,
        is_video: false,
    })
}

/// Manages playback state and a single GPU texture for the latest preview item.
pub struct SingleMediaPlayer {
    texture_name: String,
    media: Option<DecodedMedia>,
    texture: Option<egui::TextureHandle>,
    current_frame: usize,
    uploaded_frame: Option<usize>,
    pub playing: bool,
    pub looping: bool,
    last_tick: Instant,
    accum_ms: f64,
}

impl SingleMediaPlayer {
    pub fn new(texture_name: impl Into<String>) -> Self {
        Self {
            texture_name: texture_name.into(),
            media: None,
            texture: None,
            current_frame: 0,
            uploaded_frame: None,
            playing: true,
            looping: true,
            last_tick: Instant::now(),
            accum_ms: 0.0,
        }
    }

    pub fn set_media(&mut self, media: DecodedMedia) {
        self.media = Some(media);
        self.texture = None;
        self.current_frame = 0;
        self.uploaded_frame = None;
        self.playing = true;
        self.last_tick = Instant::now();
        self.accum_ms = 0.0;
    }

    pub fn clear(&mut self) {
        self.media = None;
        self.texture = None;
        self.current_frame = 0;
        self.uploaded_frame = None;
    }

    pub fn media(&self) -> Option<&DecodedMedia> {
        self.media.as_ref()
    }

    pub fn current_frame_index(&self) -> usize {
        self.current_frame
    }

    pub fn seek(&mut self, frame_index: usize) {
        if let Some(m) = &self.media {
            if !m.frames.is_empty() {
                self.current_frame = frame_index.min(m.frames.len() - 1);
                self.accum_ms = 0.0;
                self.last_tick = Instant::now();
            }
        }
    }

    pub fn step_frame(&mut self, delta: isize) {
        if let Some(m) = &self.media {
            let count = m.frames.len();
            if count > 1 {
                self.playing = false;
                let next = (self.current_frame as isize + delta).rem_euclid(count as isize) as usize;
                self.current_frame = next;
                self.accum_ms = 0.0;
            }
        }
    }

    /// Advance animation timer and ensure the current frame is uploaded to egui texture.
    pub fn update_and_texture(&mut self, ctx: &egui::Context) -> Option<&egui::TextureHandle> {
        let now = Instant::now();
        let dt_ms = now.duration_since(self.last_tick).as_secs_f64() * 1000.0;
        self.last_tick = now;

        let media = self.media.as_ref()?;
        if media.frames.is_empty() {
            return None;
        }

        if media.is_animated() && self.playing {
            self.accum_ms += dt_ms.min(250.0);
            let frame_dur = media.frames[self.current_frame].duration_ms.max(16) as f64;
            if self.accum_ms >= frame_dur {
                self.accum_ms -= frame_dur;
                if self.current_frame + 1 < media.frames.len() {
                    self.current_frame += 1;
                } else if self.looping {
                    self.current_frame = 0;
                } else {
                    self.playing = false;
                }
            }
            let next_wait = media.frames[self.current_frame].duration_ms.max(16) as u64;
            ctx.request_repaint_after(std::time::Duration::from_millis(next_wait / 2));
        }

        if self.uploaded_frame != Some(self.current_frame) || self.texture.is_none() {
            let frame = &media.frames[self.current_frame];
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width, frame.height],
                &frame.rgba,
            );
            match &mut self.texture {
                Some(tex) => tex.set(color_image, egui::TextureOptions::LINEAR),
                None => {
                    let handle = ctx.load_texture(
                        self.texture_name.clone(),
                        color_image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.texture = Some(handle);
                }
            }
            self.uploaded_frame = Some(self.current_frame);
        }

        self.texture.as_ref()
    }
}

/// Open a local file or folder in the Windows default viewer / Explorer.
pub fn open_with_system_viewer(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn()
            .with_context(|| format!("Failed to open {:?}", path))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(anyhow!("Unsupported platform"))
    }
}

/// Open the containing folder in Windows Explorer (selecting the file when possible).
pub fn open_in_explorer(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        if path.is_file() {
            std::process::Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .spawn()
                .with_context(|| format!("Failed to reveal {:?}", path))?;
        } else {
            std::process::Command::new("explorer")
                .arg(path)
                .spawn()
                .with_context(|| format!("Failed to open folder {:?}", path))?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(anyhow!("Unsupported platform"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn decode_synthetic_png_and_guess_mime() {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(4, 3, |x, y| {
            Rgba([(x * 50) as u8, (y * 80) as u8, 200, 255])
        });
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        assert_eq!(guess_image_mime("unknown", &png_bytes), "image/png");

        let decoded = decode_media_bytes("test.png".into(), &png_bytes, false, None).unwrap();
        assert!(!decoded.is_video);
        assert!(!decoded.is_animated());
        assert_eq!(decoded.frame_count(), 1);
        assert_eq!(decoded.frames[0].width, 4);
        assert_eq!(decoded.frames[0].height, 3);
        assert_eq!(decoded.frames[0].rgba.len(), 4 * 3 * 4);
    }

    #[test]
    fn downscale_preserves_bounds() {
        let rgba = vec![128u8; 2000 * 1000 * 4];
        let (w, h, out) = downscale_rgba_if_needed(2000, 1000, rgba, 500);
        assert_eq!(w, 500);
        assert_eq!(h, 250);
        assert_eq!(out.len(), 500 * 250 * 4);
    }

    #[test]
    fn player_seek_and_step() {
        let mut player = SingleMediaPlayer::new("test");
        let f = DecodedFrame {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
            duration_ms: 50,
        };
        player.set_media(DecodedMedia {
            label: "anim.gif".into(),
            frames: vec![f.clone(), f.clone(), f],
            local_path: None,
            is_video: false,
        });
        assert_eq!(player.current_frame_index(), 0);
        player.seek(2);
        assert_eq!(player.current_frame_index(), 2);
        player.step_frame(1);
        assert_eq!(player.current_frame_index(), 0);
        assert!(!player.playing);
        player.step_frame(-1);
        assert_eq!(player.current_frame_index(), 2);
    }
}
