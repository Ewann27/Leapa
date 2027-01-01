//! # clip-processor
//! Real export execution on top of `ffmpeg-sidecar` (Slice 5a): **explicit user
//! actions only** — trim, crop, multi-track audio mix and the Discord
//! target-size compressor. Never invoked in the live capture loop.
//!
//! Layout:
//! - pure builders in this file (bitrate math, crop clamping, 21:9→16:9 center
//!   crop, audio mix filtergraph, smart-trim plan, 0.88x retry) — all unit-tested;
//! - [`export::run_export`] drives FFmpeg (2-pass libx264 for exact sizes,
//!   stream-copy remux for untouched Original, smart-trim hybrid for trimmed
//!   Originals, per-stream progress + cancel);
//! - [`resolve_ffmpeg`] / [`download_ffmpeg`]: bundled LGPL `ffmpeg.exe` next to
//!   the app → cached copy → PATH → explicit ffmpeg-sidecar download.

pub mod export;
pub use export::{ExportOutcome, ExportRequest, run_export};

use std::path::{Path, PathBuf};

use core_types::{AudioTrackMix, CropRect, ExportTarget};

#[derive(Debug, thiserror::Error)]
pub enum ClipError {
    #[error("ffmpeg not found: {0}")]
    MissingBinary(String),
    #[error("ffmpeg download failed: {0}")]
    DownloadFailed(String),
    #[error("export cancelled")]
    Cancelled,
    #[error("invalid export request: {0}")]
    Invalid(String),
    #[error("processing failed: {0}")]
    Failed(String),
}

/// What FFmpeg is doing right now (shown in the Export modal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStage {
    Preparing,
    SmartTrim,
    Pass1,
    Pass2,
    Video,
    Audio,
    Finalizing,
}

impl ExportStage {
    pub fn label(self) -> &'static str {
        match self {
            ExportStage::Preparing => "Preparing",
            ExportStage::SmartTrim => "Smart-Trim",
            ExportStage::Pass1 => "Video pass 1/2",
            ExportStage::Pass2 => "Video pass 2/2",
            ExportStage::Video => "Encoding video",
            ExportStage::Audio => "Audio mix",
            ExportStage::Finalizing => "Finalizing MP4",
        }
    }
}

/// Progress callback payload (percent is 0..=100 overall).
#[derive(Debug, Clone, PartialEq)]
pub struct ExportProgress {
    pub percent: f32,
    pub stage: ExportStage,
    pub detail: String,
}

// ---------------------------------------------------------------------------
// Target sizes & bitrate math (decimal MB, per the Discord 20 MB spec)
// ---------------------------------------------------------------------------

/// Target size in decimal MB for a preset (`None` = Original quality).
pub fn target_mb_of(target: &ExportTarget) -> Option<f64> {
    match target {
        ExportTarget::Discord20 => Some(19.0),
        ExportTarget::TenMb => Some(10.0),
        ExportTarget::FiftyMb => Some(50.0),
        ExportTarget::HundredMb => Some(100.0),
        ExportTarget::SmartTrim => Some(19.0),
        ExportTarget::Custom { mb } => Some(if mb.is_finite() {
            mb.clamp(1.0, 4096.0)
        } else {
            19.0
        }),
        ExportTarget::Original => None,
    }
}

pub fn target_label_of(target: &ExportTarget) -> String {
    match target {
        ExportTarget::Discord20 => "Discord 20 MB".into(),
        ExportTarget::TenMb => "10 MB".into(),
        ExportTarget::FiftyMb => "50 MB".into(),
        ExportTarget::HundredMb => "100 MB".into(),
        ExportTarget::SmartTrim => "Smart-Trim".into(),
        ExportTarget::Custom { mb } => {
            let mb = if mb.is_finite() {
                mb.clamp(1.0, 4096.0)
            } else {
                19.0
            };
            format!("Custom {mb:.1} MB")
        }
        ExportTarget::Original => "Original".into(),
    }
}

/// Cap in bytes for a target: decimal MB × 1 000 000 (19.0 MB = 19 000 000 B).
pub fn target_bytes(mb: f64) -> u64 {
    (mb * 1_000_000.0).round() as u64
}

/// `video_kbps = (target_mb * 8000 / duration_s) - audio_kbps`.
pub fn target_bitrate_kbps(target_mb: f64, duration_s: f64, audio_kbps: u32) -> u32 {
    if duration_s <= 0.0 || target_mb <= 0.0 {
        return 0;
    }
    let total = target_mb * 8000.0 / duration_s;
    (total - audio_kbps as f64).max(100.0).round() as u32
}

/// Automatic correction when a pass overshoots the cap: 0.88× retry.
pub fn retry_kbps(kbps: u32) -> u32 {
    ((kbps as f64) * 0.88).round().max(100.0) as u32
}

/// True when the produced file exceeds the byte cap (→ 0.88× retry).
pub fn overshoots(size_bytes: u64, cap_bytes: u64) -> bool {
    size_bytes > cap_bytes
}

// ---------------------------------------------------------------------------
// Crop builders (even dimensions, inside bounds, 21:9 → 16:9 center crop)
// ---------------------------------------------------------------------------

/// Clamp a crop rect inside the frame and force even x/y/w/h (H.264).
pub fn clamp_crop(crop: CropRect, src_w: u32, src_h: u32) -> CropRect {
    let sw = src_w.max(2) & !1;
    let sh = src_h.max(2) & !1;
    let w = (crop.width.min(sw).max(2)) & !1;
    let h = (crop.height.min(sh).max(2)) & !1;
    let x = crop.x.min(sw.saturating_sub(w)) & !1;
    let y = crop.y.min(sh.saturating_sub(h)) & !1;
    CropRect {
        x,
        y,
        width: w.max(2),
        height: h.max(2),
    }
}

/// Center-crop `rect` to an exact output aspect (e.g. 16:9), even dims —
/// this is what turns a 21:9 selection into a true 16:9 center crop.
pub fn center_to_ratio(rect: CropRect, num: u32, den: u32) -> CropRect {
    if num == 0 || den == 0 {
        return CropRect {
            x: rect.x & !1,
            y: rect.y & !1,
            width: (rect.width & !1).max(2),
            height: (rect.height & !1).max(2),
        };
    }
    let ratio = num as f64 / den as f64;
    let w = (rect.width & !1).max(2);
    let h = (rect.height & !1).max(2);
    let cur = w as f64 / h as f64;
    let (nw, nh) = if cur > ratio {
        let nh = h;
        let nw = ((nh as f64 * ratio) as u32) & !1;
        (nw.max(2), nh)
    } else {
        let nw = w;
        let nh = ((nw as f64 / ratio) as u32) & !1;
        (nw, nh.max(2))
    };
    let nx = rect.x + (w - nw) / 2;
    let ny = rect.y + (h - nh) / 2;
    CropRect {
        x: nx & !1,
        y: ny & !1,
        width: nw.max(2),
        height: nh.max(2),
    }
}

/// FFmpeg `crop=w:h:x:y` filter (even dims).
pub fn crop_filter(rect: CropRect) -> String {
    format!(
        "crop={}:{}:{}:{}",
        (rect.width & !1).max(2),
        (rect.height & !1).max(2),
        rect.x & !1,
        rect.y & !1
    )
}

/// Effective crop filter: clamp → optional output-aspect center crop → string.
/// `None` when the rect covers the whole frame and no output ratio is forced.
pub fn effective_crop_filter(
    crop: Option<CropRect>,
    target_aspect: Option<(u32, u32)>,
    src_w: u32,
    src_h: u32,
) -> Option<String> {
    let base = crop.unwrap_or(CropRect {
        x: 0,
        y: 0,
        width: src_w,
        height: src_h,
    });
    let mut rect = clamp_crop(base, src_w, src_h);
    let full =
        rect.x == 0 && rect.y == 0 && rect.width == (src_w & !1) && rect.height == (src_h & !1);
    if let Some((n, d)) = target_aspect {
        rect = center_to_ratio(rect, n, d);
    }
    let clamped = clamp_crop(rect, src_w, src_h);
    if full && clamped == rect && target_aspect.is_none() {
        None
    } else {
        Some(crop_filter(clamped))
    }
}

// ---------------------------------------------------------------------------
// Audio mix plan + filtergraph
// ---------------------------------------------------------------------------

/// Result of applying mute / solo / gain to the recorded tracks.
#[derive(Debug, Clone, PartialEq)]
pub struct MixPlan {
    /// (track index, linear gain) for tracks that are audible.
    pub audible: Vec<(usize, f32)>,
    /// True when at least one track is soloed (others are silenced).
    pub solo_mode: bool,
    /// True when every track is unmuted, no solo, gain 100 %.
    pub all_default: bool,
}

/// Apply mute/solo/gain across `n_tracks` (tracks missing from `audio` use
/// defaults). Solo semantics: if any audible solo exists, only soloed tracks
/// play; 0 % gain is silent.
pub fn plan_mix(audio: &[AudioTrackMix], n_tracks: usize) -> MixPlan {
    let any_solo = audio
        .iter()
        .any(|a| a.index < n_tracks as u32 && a.solo && !a.muted && a.gain_pct > 0.0);
    let mut audible = Vec::new();
    let mut all_default = n_tracks > 0;
    for i in 0..n_tracks {
        let m = audio.iter().find(|a| a.index == i as u32);
        let (muted, solo, gain) = m
            .map(|m| (m.muted, m.solo, m.gain_pct.clamp(0.0, 200.0)))
            .unwrap_or((false, false, 100.0));
        if muted || gain <= 0.0 || (any_solo && !solo) {
            all_default = false;
            continue;
        }
        if (gain - 100.0).abs() > 0.01 || solo {
            all_default = false;
        }
        audible.push((i, gain / 100.0));
    }
    MixPlan {
        audible,
        solo_mode: any_solo,
        all_default,
    }
}

/// Filtergraph that mixes the audible tracks into one stereo 48 kHz `[aout]`.
pub fn audio_mix_filter(plan: &MixPlan) -> String {
    if plan.audible.is_empty() {
        return "anullsrc=r=48000:cl=stereo,aformat=sample_fmts=fltp:channel_layouts=stereo[aout]"
            .into();
    }
    let mut parts: Vec<String> = Vec::new();
    for (k, (idx, gain)) in plan.audible.iter().enumerate() {
        parts.push(format!("[0:a:{idx}]volume={gain:.3}[m{k}]"));
    }
    if plan.audible.len() == 1 {
        parts.push(
            "[m0]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[aout]".into(),
        );
    } else {
        let ins: String = (0..plan.audible.len()).map(|k| format!("[m{k}]")).collect();
        parts.push(format!(
            "{ins}amix=inputs={}:duration=longest:normalize=0,alimiter=limit=0.97,aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[aout]",
            plan.audible.len()
        ));
    }
    parts.join(";")
}

// ---------------------------------------------------------------------------
// Smart-Trim plan (head/tail re-encode, middle stream copy)
// ---------------------------------------------------------------------------

/// Hybrid smart-trim windows in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmartTrimPlan {
    /// Re-encoded head: `[start, next keyframe)`.
    pub head: (f64, f64),
    /// Stream-copied middle: `[first keyframe, last keyframe)`.
    pub middle: (f64, f64),
    /// Re-encoded tail: `[last keyframe, end)`.
    pub tail: (f64, f64),
}

/// Plan the hybrid trim from sorted keyframe times (seconds). Returns `None`
/// when the window is too short or there is no usable interior keyframe.
pub fn plan_smart_trim(keyframes: &[f64], start: f64, end: f64) -> Option<SmartTrimPlan> {
    let span = end - start;
    if !span.is_finite() || span <= 0.6 {
        return None;
    }
    let k1 = *keyframes.iter().find(|k| **k > start + 0.05)?;
    let k2 = *keyframes
        .iter()
        .rev()
        .find(|k| **k < end - 0.05 && **k >= k1)?;
    if k1 >= k2 || k2 - k1 < 0.2 {
        return None;
    }
    Some(SmartTrimPlan {
        head: (start, k1),
        middle: (k1, k2),
        tail: (k2, end),
    })
}

/// Parse an FFmpeg progress timestamp (`HH:MM:SS.xx`) into seconds.
pub fn time_to_seconds(t: &str) -> Option<f64> {
    let t = t.trim();
    let neg = t.starts_with('-');
    let t = t.trim_start_matches('-');
    let mut parts = t.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let v = h * 3600.0 + m * 60.0 + s;
    Some(if neg { -v } else { v })
}

/// Encoder key used in the export file name.
pub fn target_tag(target: &ExportTarget) -> String {
    match target {
        ExportTarget::Discord20 => "discord20".into(),
        ExportTarget::TenMb => "10mb".into(),
        ExportTarget::FiftyMb => "50mb".into(),
        ExportTarget::HundredMb => "100mb".into(),
        ExportTarget::SmartTrim => "smarttrim".into(),
        ExportTarget::Custom { mb } => {
            let mb = if mb.is_finite() {
                mb.clamp(1.0, 4096.0)
            } else {
                19.0
            };
            format!("custom{mb:.0}mb")
        }
        ExportTarget::Original => "original".into(),
    }
}

// ---------------------------------------------------------------------------
// FFmpeg binary resolver (bundled → cache → PATH → explicit download)
// ---------------------------------------------------------------------------

/// Result of looking for an FFmpeg binary (never downloads).
pub fn resolve_ffmpeg(cache_dir: &Path) -> Result<PathBuf, ClipError> {
    if let Ok(p) = std::env::var("LEAPA_FFMPEG") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for cand in [
            dir.join("ffmpeg.exe"),
            dir.join("ffmpeg").join("ffmpeg.exe"),
            dir.join("ffmpeg").join("bin").join("ffmpeg.exe"),
        ] {
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    let cached = cache_dir.join("ffmpeg.exe");
    if cached.is_file() {
        return Ok(cached);
    }
    if let Some(p) = find_on_path("ffmpeg.exe") {
        return Ok(p);
    }
    Err(ClipError::MissingBinary(format!(
        "no bundled ffmpeg.exe next to the app, no cached copy in {} and none on PATH",
        cache_dir.display()
    )))
}

fn find_on_path(exe: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStage {
    Downloading,
    Unpacking,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownloadProgress {
    pub stage: DownloadStage,
    pub downloaded: u64,
    pub total: u64,
}

/// Primary download: BtbN FFmpeg-Builds **LGPL** Windows x64 archive on GitHub
/// (fast CDN + LGPL compliance). Falls back to the ffmpeg-sidecar default
/// (gyan.dev essentials) if the first URL fails.
const PRIMARY_FFMPEG_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip";

/// Download FFmpeg with `ffmpeg-sidecar` into `cache_dir` (explicit first-use
/// action; progress is reported through `on_progress`). Tries the LGPL BtbN
/// archive first, then the ffmpeg-sidecar default URL.
pub fn download_ffmpeg(
    cache_dir: &Path,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf, ClipError> {
    use ffmpeg_sidecar::download::{
        FfmpegDownloadProgressEvent, download_ffmpeg_package_with_progress, ffmpeg_download_url,
        unpack_ffmpeg_without_extras,
    };
    std::fs::create_dir_all(cache_dir)
        .map_err(|e| ClipError::DownloadFailed(format!("create {}: {e}", cache_dir.display())))?;
    let mut urls: Vec<String> = vec![PRIMARY_FFMPEG_URL.to_string()];
    if let Ok(u) = ffmpeg_download_url()
        && u != PRIMARY_FFMPEG_URL
    {
        urls.push(u.to_string());
    }
    let mut last_err = String::new();
    for url in urls {
        on_progress(DownloadProgress {
            stage: DownloadStage::Downloading,
            downloaded: 0,
            total: 0,
        });
        // ffmpeg-sidecar asks for an `Fn` callback; RefCell keeps FnMut ergonomics.
        let progress_cell = std::cell::RefCell::new(&mut on_progress);
        let downloaded = download_ffmpeg_package_with_progress(&url, cache_dir, |ev| {
            if let FfmpegDownloadProgressEvent::Downloading {
                total_bytes,
                downloaded_bytes,
            } = ev
            {
                (progress_cell.borrow_mut())(DownloadProgress {
                    stage: DownloadStage::Downloading,
                    downloaded: downloaded_bytes,
                    total: total_bytes,
                });
            }
        });
        let archive = match downloaded {
            Ok(a) => a,
            Err(e) => {
                last_err = format!("{url}: {e}");
                continue;
            }
        };
        on_progress(DownloadProgress {
            stage: DownloadStage::Unpacking,
            downloaded: 0,
            total: 0,
        });
        let unpacked = unpack_ffmpeg_without_extras(&archive, cache_dir);
        let _ = std::fs::remove_file(&archive);
        if let Err(e) = unpacked {
            last_err = format!("unpack {url}: {e}");
            continue;
        }
        let bin = cache_dir.join("ffmpeg.exe");
        if bin.is_file() {
            return Ok(bin);
        }
        if let Ok(p) = resolve_ffmpeg(cache_dir) {
            return Ok(p);
        }
        last_err = format!("{url}: archive contained no ffmpeg.exe");
    }
    Err(ClipError::DownloadFailed(if last_err.is_empty() {
        "no download URL available".into()
    } else {
        last_err
    }))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn mix(index: u32, muted: bool, solo: bool, gain: f32) -> AudioTrackMix {
        AudioTrackMix {
            index,
            muted,
            solo,
            gain_pct: gain,
        }
    }

    #[test]
    fn discord_20_targets_19_decimal_mb_and_bitrate_formula() {
        assert_eq!(target_mb_of(&ExportTarget::Discord20), Some(19.0));
        assert_eq!(target_bytes(19.0), 19_000_000);
        assert_eq!(target_label_of(&ExportTarget::Discord20), "Discord 20 MB");
        // 19 MB in 8 s with 192 kbps audio: 19*8000/8 - 192 = 18808 kbps.
        assert_eq!(target_bitrate_kbps(19.0, 8.0, 192), 18_808);
        // 4 s clip: 19*8000/4 - 384 = 37616.
        assert_eq!(target_bitrate_kbps(19.0, 4.0, 384), 37_616);
        assert_eq!(target_bitrate_kbps(19.0, 0.0, 192), 0);
        let custom = target_mb_of(&ExportTarget::Custom { mb: 5000.0 }).unwrap();
        assert_eq!(custom, 4096.0);
        assert_eq!(target_mb_of(&ExportTarget::Original), None);
        assert_eq!(target_tag(&ExportTarget::Discord20), "discord20");
    }

    #[test]
    fn retry_multiplier_is_point_88_and_triggers_on_overshoot() {
        assert_eq!(retry_kbps(10_000), 8_800);
        assert_eq!(retry_kbps(18_808), 16_551);
        assert!(overshoots(19_000_001, 19_000_000));
        assert!(!overshoots(19_000_000, 19_000_000));
        // Two consecutive retries stay above the floor.
        assert_eq!(retry_kbps(retry_kbps(300)), 232);
    }

    #[test]
    fn crop_clamps_even_inside_bounds() {
        let src = (1920u32, 1080u32);
        assert_eq!(
            crop_filter(clamp_crop(
                CropRect {
                    x: 0,
                    y: 0,
                    width: 1921,
                    height: 1081
                },
                src.0,
                src.1
            )),
            "crop=1920:1080:0:0"
        );
        // Odd origin + overshoot → even and pinned inside.
        let c = clamp_crop(
            CropRect {
                x: 1875,
                y: 1033,
                width: 300,
                height: 201,
            },
            src.0,
            src.1,
        );
        assert_eq!(c.x % 2, 0);
        assert_eq!(c.y % 2, 0);
        assert!(c.x + c.width <= 1920 && c.y + c.height <= 1080);
        assert_eq!(c.width % 2, 0);
        assert_eq!(c.height % 2, 0);
        // Tiny crop becomes at least 2×2.
        let tiny = clamp_crop(
            CropRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            src.0,
            src.1,
        );
        assert_eq!((tiny.width, tiny.height), (2, 2));
    }

    #[test]
    fn ultrawide_selection_becomes_16_by_9_center_crop() {
        // 21:9 selection inside a 1920x1080 frame: 1920x822 at y=129.
        let sel = CropRect {
            x: 0,
            y: 129,
            width: 1920,
            height: 822,
        };
        let out = center_to_ratio(sel, 16, 9);
        // 21/9 = 2.333 > 16/9 = 1.778 → width shrinks to h*16/9 = 1461 (even).
        assert_eq!(out.height, 822);
        assert_eq!(out.width % 2, 0);
        assert!((out.width as f64 / out.height as f64 - 16.0 / 9.0).abs() < 0.01);
        assert_eq!(out.x, ((1920 - out.width) / 2) & !1);
        // The filter string reflects the 16:9 center crop, not the 21:9 box.
        let f = effective_crop_filter(Some(sel), Some((16, 9)), 1920, 1080).unwrap();
        // y = 129 → even floor 128 (x/y are forced even for H.264).
        assert_eq!(f, format!("crop={}:822:{}:128", out.width, out.x & !1));
        // A 9:16 portrait target shrinks width instead (822 * 9/16 = 462).
        let p = center_to_ratio(sel, 9, 16);
        assert_eq!(p.width, 462);
        assert_eq!(p.height, 822);
        assert_eq!(p.x % 2, 0);
        // Full frame without ratio → no filter needed.
        assert_eq!(effective_crop_filter(None, None, 1920, 1080), None);
    }

    #[test]
    fn audio_mix_plan_handles_mute_solo_gain_and_silence() {
        let tracks = 2;
        // Defaults.
        let p = plan_mix(&[], tracks);
        assert!(p.all_default && !p.solo_mode);
        assert_eq!(p.audible, vec![(0, 1.0), (1, 1.0)]);
        let g = audio_mix_filter(&p);
        assert!(g.contains("[0:a:0]volume=1.000[m0]"));
        assert!(g.contains("amix=inputs=2"));
        assert!(g.contains("alimiter"));
        // Mute track 1, boost track 0 to 150 %.
        let p = plan_mix(
            &[mix(0, false, false, 150.0), mix(1, true, false, 100.0)],
            tracks,
        );
        assert!(!p.all_default);
        assert_eq!(p.audible, vec![(0, 1.5)]);
        let g = audio_mix_filter(&p);
        assert!(g.contains("[0:a:0]volume=1.500[m0]"));
        assert!(!g.contains("amix"));
        assert!(g.contains("aresample=48000"));
        // Solo track 0 → track 1 silenced even though unmuted.
        let p = plan_mix(
            &[mix(0, false, true, 100.0), mix(1, false, false, 100.0)],
            tracks,
        );
        assert!(p.solo_mode && !p.all_default);
        assert_eq!(p.audible, vec![(0, 1.0)]);
        // 0 % gain is silent; everything silent → anullsrc.
        let p = plan_mix(
            &[mix(0, false, false, 0.0), mix(1, true, false, 100.0)],
            tracks,
        );
        assert!(p.audible.is_empty());
        assert!(audio_mix_filter(&p).starts_with("anullsrc=r=48000:cl=stereo"));
    }

    #[test]
    fn smart_trim_planner_picks_interior_keyframes() {
        // 2 s GOP: keyframes at 0, 2, 4, 6, 8.
        let kf = [0.0, 2.0, 4.0, 6.0, 8.0];
        // Trim 1.0 → 7.0: head [1, 2), copy [2, 6), tail [6, 7).
        let p = plan_smart_trim(&kf, 1.0, 7.0).unwrap();
        assert_eq!(p.head, (1.0, 2.0));
        assert_eq!(p.middle, (2.0, 6.0));
        assert_eq!(p.tail, (6.0, 7.0));
        // Whole clip: head [0,2), copy [2,6) and the last GOP is the tail [6,8).
        let p = plan_smart_trim(&kf, 0.0, 8.0).unwrap();
        assert_eq!(p.head, (0.0, 2.0));
        assert_eq!(p.middle, (2.0, 6.0));
        assert_eq!(p.tail, (6.0, 8.0));
        // A clip with no keyframe right at the end copies up to the final GOP.
        let p = plan_smart_trim(&[0.0, 2.0, 4.0, 6.0], 0.0, 8.0).unwrap();
        assert_eq!(p.middle, (2.0, 6.0));
        assert_eq!(p.tail, (6.0, 8.0));
        // Too short or no interior keyframe → full re-encode fallback.
        assert!(plan_smart_trim(&kf, 0.2, 0.5).is_none());
        assert!(plan_smart_trim(&[0.0], 0.0, 5.0).is_none());
    }

    #[test]
    fn ffmpeg_progress_time_parses() {
        assert_eq!(time_to_seconds("00:00:03.20"), Some(3.2));
        assert_eq!(time_to_seconds("01:02:03.50"), Some(3723.5));
        assert_eq!(time_to_seconds("bogus"), None);
        assert_eq!(time_to_seconds("-00:00:01.00"), Some(-1.0));
    }
}
