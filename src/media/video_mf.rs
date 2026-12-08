//! Video frame decoder for single-item preview:
//! Primary: Windows Media Foundation (`IMFSourceReader`, zero external dependencies).
//! Fallback: local `ffmpeg` / `ffprobe` CLI if available on PATH (e.g. for WebM/VP9/AV1).

use anyhow::{anyhow, Context, Result};
use std::path::Path;

/// A single decoded RGBA frame with display duration in milliseconds.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub duration_ms: u32,
}

/// Limits to protect RAM on memory-constrained machines.
const MAX_VIDEO_FRAMES: usize = 360;
const MAX_PREVIEW_LONG_EDGE: usize = 960;

/// Downscale an RGBA frame using fast bilinear-ish nearest/box sampling if it exceeds `max_edge`.
pub fn downscale_rgba_if_needed(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    max_edge: usize,
) -> (usize, usize, Vec<u8>) {
    let long_edge = width.max(height);
    if long_edge <= max_edge || width == 0 || height == 0 {
        return (width, height, rgba);
    }
    let scale = max_edge as f64 / long_edge as f64;
    let new_w = ((width as f64 * scale).round() as usize).max(1);
    let new_h = ((height as f64 * scale).round() as usize).max(1);
    let mut out = vec![0u8; new_w * new_h * 4];
    for ny in 0..new_h {
        let sy = (ny * height) / new_h;
        for nx in 0..new_w {
            let sx = (nx * width) / new_w;
            let src_idx = (sy * width + sx) * 4;
            let dst_idx = (ny * new_w + nx) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
        }
    }
    (new_w, new_h, out)
}

/// Decode a video file into RGBA frames (trying Windows Media Foundation first, then `ffmpeg`).
pub fn decode_video_file(path: &Path) -> Result<Vec<DecodedFrame>> {
    #[cfg(windows)]
    {
        match decode_video_media_foundation(path) {
            Ok(frames) if !frames.is_empty() => return Ok(frames),
            Ok(_) => {
                tracing::warn!("Media Foundation returned 0 frames for {:?}; trying ffmpeg fallback", path);
            }
            Err(mf_err) => {
                tracing::warn!(
                    "Media Foundation decode failed for {:?}: {}; trying ffmpeg fallback",
                    path,
                    mf_err
                );
                if let Ok(frames) = decode_video_ffmpeg_fallback(path) {
                    if !frames.is_empty() {
                        return Ok(frames);
                    }
                }
                return Err(anyhow!(
                    "動画のデコードに失敗しました (Media Foundation: {} / ffmpeg フォールバックも利用不可)",
                    mf_err
                ));
            }
        }
    }

    decode_video_ffmpeg_fallback(path)
}

#[cfg(windows)]
fn decode_video_media_foundation(path: &Path) -> Result<Vec<DecodedFrame>> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader,
        MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFShutdown, MFStartup,
        MFMediaType_Video, MFVideoFormat_RGB32, MFSTARTUP_NOSOCKET, MF_MT_DEFAULT_STRIDE,
        MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
        MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct MfGuard;
    impl Drop for MfGuard {
        fn drop(&mut self) {
            let _ = unsafe { MFShutdown() };
        }
    }

    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = if hr.is_ok() {
            true
        } else if hr == RPC_E_CHANGED_MODE {
            false
        } else {
            return Err(anyhow!("CoInitializeEx failed: {:?}", hr));
        };
        let _com_guard = ComGuard(should_uninit);

        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
            .context("MFStartup failed")?;
        let _mf_guard = MfGuard;

        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).context("MFCreateAttributes failed")?;
        let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes returned null"))?;
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .context("SetUINT32(MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING) failed")?;

        let wide_path = HSTRING::from(path.as_os_str());
        let reader: IMFSourceReader = MFCreateSourceReaderFromURL(&wide_path, Some(&attrs))
            .with_context(|| format!("MFCreateSourceReaderFromURL failed for {:?}", path))?;

        let stream_index = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

        // Request RGB32 output frames.
        let req_type: IMFMediaType = MFCreateMediaType().context("MFCreateMediaType failed")?;
        req_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .context("SetGUID(MF_MT_MAJOR_TYPE) failed")?;
        req_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .context("SetGUID(MF_MT_SUBTYPE) failed")?;
        reader
            .SetCurrentMediaType(stream_index, None, &req_type)
            .context("SetCurrentMediaType(RGB32) failed")?;

        let actual_type: IMFMediaType = reader
            .GetCurrentMediaType(stream_index)
            .context("GetCurrentMediaType failed")?;

        let frame_size = actual_type
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .context("GetUINT64(MF_MT_FRAME_SIZE) failed")?;
        let width = (frame_size >> 32) as usize;
        let height = (frame_size & 0xFFFF_FFFF) as usize;
        if width == 0 || height == 0 {
            return Err(anyhow!("Invalid video dimensions: {}x{}", width, height));
        }

        let default_duration_ms: u32 = actual_type
            .GetUINT64(&MF_MT_FRAME_RATE)
            .ok()
            .and_then(|packed| {
                let num = (packed >> 32) as f64;
                let den = (packed & 0xFFFF_FFFF) as f64;
                if num > 0.0 && den > 0.0 {
                    Some(((den / num) * 1000.0).round().clamp(10.0, 1000.0) as u32)
                } else {
                    None
                }
            })
            .unwrap_or(42); // ~24fps fallback

        let stride_i32: i32 = actual_type
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|v| v as i32)
            .unwrap_or((width * 4) as i32);

        let mut frames: Vec<DecodedFrame> = Vec::new();
        let mut prev_timestamp_100ns: Option<i64> = None;

        while frames.len() < MAX_VIDEO_FRAMES {
            let mut flags: u32 = 0;
            let mut timestamp: i64 = 0;
            let mut sample: Option<IMFSample> = None;

            reader
                .ReadSample(
                    stream_index,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
                .context("IMFSourceReader::ReadSample failed")?;

            if (flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)) != 0 {
                break;
            }
            let Some(sample) = sample else {
                continue;
            };

            // Update previous frame duration using actual PTS delta when available.
            if let Some(prev_ts) = prev_timestamp_100ns {
                if let Some(last) = frames.last_mut() {
                    let delta_ms = ((timestamp - prev_ts) / 10_000).clamp(10, 1000) as u32;
                    last.duration_ms = delta_ms;
                }
            }
            prev_timestamp_100ns = Some(timestamp);

            let buffer: IMFMediaBuffer = sample
                .ConvertToContiguousBuffer()
                .context("ConvertToContiguousBuffer failed")?;

            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut current_len: u32 = 0;
            buffer
                .Lock(&mut data_ptr, None, Some(&mut current_len))
                .context("IMFMediaBuffer::Lock failed")?;

            let copy_res = (|| -> Result<Vec<u8>> {
                if data_ptr.is_null() {
                    return Err(anyhow!("Locked buffer returned null pointer"));
                }
                let src = std::slice::from_raw_parts(data_ptr, current_len as usize);
                let abs_stride = stride_i32.unsigned_abs() as usize;
                let row_stride = if abs_stride >= width * 4 {
                    abs_stride
                } else {
                    width * 4
                };
                if src.len() < row_stride * height {
                    return Err(anyhow!(
                        "Frame buffer too small: {} < {}",
                        src.len(),
                        row_stride * height
                    ));
                }
                let bottom_up = stride_i32 < 0;
                let mut rgba = vec![0u8; width * height * 4];
                for y in 0..height {
                    let src_y = if bottom_up { height - 1 - y } else { y };
                    let src_row = &src[src_y * row_stride..src_y * row_stride + width * 4];
                    let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
                    // RGB32 in Media Foundation is B, G, R, X in little-endian memory.
                    for x in 0..width {
                        let i = x * 4;
                        dst_row[i] = src_row[i + 2]; // R
                        dst_row[i + 1] = src_row[i + 1]; // G
                        dst_row[i + 2] = src_row[i]; // B
                        dst_row[i + 3] = 255; // A
                    }
                }
                Ok(rgba)
            })();

            let _ = buffer.Unlock();
            let rgba = copy_res?;

            let (fw, fh, rgba) =
                downscale_rgba_if_needed(width, height, rgba, MAX_PREVIEW_LONG_EDGE);
            frames.push(DecodedFrame {
                width: fw,
                height: fh,
                rgba,
                duration_ms: default_duration_ms,
            });
        }

        Ok(frames)
    }
}

/// Optional fallback using local `ffprobe` + `ffmpeg` if installed on PATH.
fn decode_video_ffmpeg_fallback(path: &Path) -> Result<Vec<DecodedFrame>> {
    use std::process::Command;

    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(path)
        .output()
        .context("ffprobe not available")?;

    if !probe.status.success() {
        return Err(anyhow!("ffprobe failed"));
    }
    let meta = String::from_utf8_lossy(&probe.stdout).trim().to_string();
    let parts: Vec<&str> = meta.split('x').collect();
    if parts.len() < 2 {
        return Err(anyhow!("unexpected ffprobe output: {}", meta));
    }
    let src_w: usize = parts[0].parse().context("parse width")?;
    let src_h: usize = parts[1].parse().context("parse height")?;
    let fps: f64 = parts
        .get(2)
        .and_then(|rate| {
            let (n, d) = rate.split_once('/')?;
            let n: f64 = n.parse().ok()?;
            let d: f64 = d.parse().ok()?;
            if d > 0.0 && n > 0.0 {
                Some(n / d)
            } else {
                None
            }
        })
        .unwrap_or(24.0)
        .clamp(1.0, 60.0);

    let (dst_w, dst_h) = if src_w.max(src_h) > MAX_PREVIEW_LONG_EDGE {
        let scale = MAX_PREVIEW_LONG_EDGE as f64 / src_w.max(src_h) as f64;
        (
            (((src_w as f64 * scale).round() as usize) & !1).max(2),
            (((src_h as f64 * scale).round() as usize) & !1).max(2),
        )
    } else {
        (src_w, src_h)
    };

    let scale_filter = format!("scale={}:{}", dst_w, dst_h);
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-vf",
            &scale_filter,
            "-frames:v",
            &MAX_VIDEO_FRAMES.to_string(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .output()
        .context("ffmpeg not available")?;

    if !out.status.success() {
        return Err(anyhow!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let frame_bytes = dst_w * dst_h * 4;
    if frame_bytes == 0 {
        return Err(anyhow!("invalid target dimensions"));
    }
    let duration_ms = (1000.0 / fps).round().clamp(16.0, 1000.0) as u32;
    let mut frames = Vec::new();
    for chunk in out.stdout.chunks_exact(frame_bytes) {
        frames.push(DecodedFrame {
            width: dst_w,
            height: dst_h,
            rgba: chunk.to_vec(),
            duration_ms,
        });
    }
    Ok(frames)
}
