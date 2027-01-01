//! FFmpeg execution for clip exports (Slice 5a). Runs **only** on explicit
//! user export actions — never in the live capture loop.
//!
//! Encoder selection at runtime: `libx264` (2-pass VBR, exact size) when the
//! ffmpeg binary has it; otherwise hardware H.264 (`h264_amf` / `h264_nvenc` /
//! `h264_qsv` / `h264_mf`, then `libopenh264`) via constrained bitrate with
//! automatic 0.88× retry when a pass overshoots the target cap. The LGPL BtbN
//! build has no libx264, so the hardware path is the default for it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use core_types::{AudioTrackMix, CropRect, ExportTarget, TrimRange};
use ffmpeg_sidecar::command::FfmpegCommand;
use ffmpeg_sidecar::event::{FfmpegEvent, LogLevel};

use crate::{
    ClipError, ExportProgress, ExportStage, audio_mix_filter, effective_crop_filter, overshoots,
    plan_mix, plan_smart_trim, retry_kbps, target_bitrate_kbps, target_bytes, target_label_of,
    target_mb_of, time_to_seconds,
};

/// Everything the exporter needs for one clip (built by the daemon).
#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub input: PathBuf,
    pub output: PathBuf,
    pub temp_dir: PathBuf,
    pub source_duration_us: u64,
    pub source_size_bytes: u64,
    pub source_width: u32,
    pub source_height: u32,
    /// Sorted video keyframe times in seconds (for the smart-trim hybrid).
    pub keyframes: Vec<f64>,
    pub trim: Option<TrimRange>,
    pub crop: Option<CropRect>,
    /// Output aspect constraint, e.g. `(16, 9)` for the 21:9 → 16:9 preset.
    pub target_aspect: Option<(u32, u32)>,
    pub audio: Vec<AudioTrackMix>,
    pub audio_tracks: usize,
    /// AAC bitrate per encoded track in kbps (96/128/160/192).
    pub audio_bitrate_kbps: u32,
    pub target: ExportTarget,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportOutcome {
    pub output: PathBuf,
    pub size_bytes: u64,
    pub video_kbps: u32,
    pub audio_kbps: u32,
    pub passes: u8,
    /// `remux` | `smart-trim` | `two-pass` | `hw-bitrate` | `single-pass`
    pub mode: &'static str,
    /// True when the final file still exceeds the target cap after retries.
    pub over_cap: bool,
    pub target_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum H264Encoder {
    Libx264,
    Hardware(String),
}

/// Run `ffmpeg -hide_banner -encoders` and parse the encoder names.
fn probe_encoders(ffmpeg: &Path) -> Vec<String> {
    let mut cmd = FfmpegCommand::new_with_path(ffmpeg);
    cmd.args(["-hide_banner", "-encoders"]);
    cmd.create_no_window();
    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };
    let mut text = String::new();
    if let Some(mut so) = child.take_stdout() {
        let _ = so.read_to_string(&mut text);
    }
    if let Some(mut se) = child.take_stderr() {
        let mut err = String::new();
        let _ = se.read_to_string(&mut err);
        text.push('\n');
        text.push_str(&err);
    }
    let _ = child.wait();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let Some(flags) = it.next() else { continue };
        if flags.len() < 6 || !flags.starts_with('V') {
            continue;
        }
        if let Some(name) = it.next() {
            out.push(name.to_string());
        }
    }
    out
}

/// Pick the best H.264 encoder the binary actually has.
fn pick_h264(available: &[String]) -> Option<H264Encoder> {
    let has = |n: &str| available.iter().any(|e| e == n);
    if has("libx264") {
        return Some(H264Encoder::Libx264);
    }
    for cand in [
        "h264_amf",
        "h264_nvenc",
        "h264_qsv",
        "h264_mf",
        "libopenh264",
    ] {
        if has(cand) {
            return Some(H264Encoder::Hardware(cand.to_string()));
        }
    }
    None
}

/// Rate-controlled encoder args for the hardware/OpenH264 path.
fn hw_video_args(enc: &str, kbps: u32) -> Vec<String> {
    vec![
        "-c:v".into(),
        enc.into(),
        "-b:v".into(),
        format!("{kbps}k"),
        "-pix_fmt".into(),
        "yuv420p".into(),
    ]
}

fn libx264_args(extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "medium".into(),
    ];
    v.extend(extra.iter().map(|s| s.to_string()));
    v.push("-pix_fmt".into());
    v.push("yuv420p".into());
    v
}

fn emit(
    on: &mut dyn FnMut(ExportProgress),
    base: f32,
    span: f32,
    frac: f64,
    stage: ExportStage,
    detail: &str,
) {
    let percent = (base + span * frac.clamp(0.0, 1.0) as f32).clamp(0.0, 100.0);
    on(ExportProgress {
        percent,
        stage,
        detail: detail.to_string(),
    });
}

/// Run FFmpeg with `ffmpeg-sidecar`, parsing progress (`time=`) and honouring
/// the cancel flag (the child is killed and reaped).
fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[String],
    duration_s: Option<f64>,
    mut on_frac: impl FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ClipError> {
    let mut cmd = FfmpegCommand::new_with_path(ffmpeg);
    cmd.args(args.iter());
    cmd.create_no_window();
    let mut child = cmd
        .spawn()
        .map_err(|e| ClipError::Failed(format!("spawn ffmpeg ({}): {e}", ffmpeg.display())))?;
    let mut iter = child
        .iter()
        .map_err(|e| ClipError::Failed(format!("ffmpeg pipe: {e}")))?;
    let mut errors: Vec<String> = Vec::new();
    let mut canceled = false;
    for evt in &mut iter {
        match evt {
            FfmpegEvent::Progress(p) => {
                if let (Some(total), Some(t)) = (duration_s, time_to_seconds(&p.time))
                    && total > 0.0
                {
                    on_frac((t / total).clamp(0.0, 1.0));
                }
            }
            FfmpegEvent::Log(LogLevel::Error, m) | FfmpegEvent::Log(LogLevel::Fatal, m) => {
                let m = m.trim();
                if !m.is_empty() {
                    errors.push(m.to_string());
                    if errors.len() > 5 {
                        errors.remove(0);
                    }
                }
            }
            FfmpegEvent::Error(m) => errors.push(m),
            _ => {}
        }
        if cancel.load(Ordering::Relaxed) {
            canceled = true;
            break;
        }
    }
    drop(iter);
    if canceled {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ClipError::Cancelled);
    }
    let status = child
        .wait()
        .map_err(|e| ClipError::Failed(format!("ffmpeg wait: {e}")))?;
    if !status.success() {
        let msg = if errors.is_empty() {
            format!("ffmpeg exited with {status}")
        } else {
            errors.join(" | ")
        };
        return Err(ClipError::Failed(msg));
    }
    Ok(())
}

fn s(v: impl ToString) -> String {
    v.to_string()
}

fn base_input_args(start: f64, dur: f64, input: &Path) -> Vec<String> {
    vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-stats".into(),
        "-stats_period".into(),
        "0.25".into(),
        "-ss".into(),
        format!("{start:.6}"),
        "-t".into(),
        format!("{dur:.6}"),
        "-i".into(),
        s(input.display()),
    ]
}

/// Audio mapping/encoding args shared by the final passes.
fn audio_args(keep_tracks: bool, n_tracks: usize, mixgraph: &str) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    if keep_tracks {
        a.extend(["-map".into(), "0:v:0".into()]);
        for i in 0..n_tracks {
            a.push("-map".into());
            a.push(format!("0:a:{i}"));
        }
    } else {
        a.extend(["-filter_complex".into(), mixgraph.to_string()]);
        a.extend([
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "[aout]".into(),
        ]);
    }
    a
}

fn audio_encode_args(per_track_kbps: u32) -> Vec<String> {
    vec![
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        format!("{per_track_kbps}k"),
        "-ar".into(),
        "48000".into(),
        "-ac".into(),
        "2".into(),
        "-movflags".into(),
        "+faststart".into(),
        "-f".into(),
        "mp4".into(),
    ]
}

/// Encode one smart-trim part to MPEG-TS.
#[allow(clippy::too_many_arguments)]
fn smart_trim_part(
    ffmpeg: &Path,
    input: &Path,
    a: f64,
    b: f64,
    out: &Path,
    enc: &H264Encoder,
    quality_kbps: u32,
    cancel: &AtomicBool,
    mut on_frac: impl FnMut(f64),
) -> Result<(), ClipError> {
    let mut args = base_input_args(a, b - a, input);
    args.extend(["-an".into()]);
    match enc {
        H264Encoder::Libx264 => args.extend(
            [
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p",
            ]
            .iter()
            .map(|x| x.to_string()),
        ),
        H264Encoder::Hardware(n) => args.extend(hw_video_args(n, quality_kbps)),
    }
    args.extend(["-f".into(), "mpegts".into()]);
    args.push(s(out.display()));
    run_ffmpeg(ffmpeg, &args, Some(b - a), &mut on_frac, cancel)
}

fn remove_passlogs(prefix: &Path) {
    let mut base = prefix.as_os_str().to_owned();
    base.push("-0.log");
    let _ = std::fs::remove_file(PathBuf::from(&base));
    let mut mb = prefix.as_os_str().to_owned();
    mb.push("-0.log.mbtree");
    let _ = std::fs::remove_file(PathBuf::from(&mb));
}

/// Execute one export job.
pub fn run_export(
    ffmpeg: &Path,
    req: &ExportRequest,
    on_progress: &mut dyn FnMut(ExportProgress),
    cancel: &AtomicBool,
) -> Result<ExportOutcome, ClipError> {
    let src_dur = req.source_duration_us as f64 / 1e6;
    if src_dur <= 0.05 {
        return Err(ClipError::Invalid("source duration unknown".into()));
    }
    if !req.input.is_file() {
        return Err(ClipError::Invalid("input clip missing".into()));
    }
    let start = req
        .trim
        .map(|t| (t.start_us as f64 / 1e6).clamp(0.0, src_dur))
        .unwrap_or(0.0);
    let end = req
        .trim
        .map(|t| (t.end_us as f64 / 1e6).clamp(0.0, src_dur))
        .unwrap_or(src_dur);
    if end <= start + 0.05 {
        return Err(ClipError::Invalid("trim range is empty".into()));
    }
    let dur = end - start;
    let trimmed = start > 0.001 || end < src_dur - 0.001;
    if let Some(parent) = req.output.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ClipError::Failed(format!("create output dir: {e}")))?;
    }
    std::fs::create_dir_all(&req.temp_dir)
        .map_err(|e| ClipError::Failed(format!("create temp dir: {e}")))?;

    emit(
        on_progress,
        0.0,
        0.0,
        0.0,
        ExportStage::Preparing,
        "Selecting encoder",
    );
    let enc = pick_h264(&probe_encoders(ffmpeg)).ok_or_else(|| {
        ClipError::Failed(
            "ffmpeg has no H.264 encoder (need libx264, h264_amf, h264_nvenc, h264_qsv, h264_mf or libopenh264)".into(),
        )
    })?;

    let plan = plan_mix(&req.audio, req.audio_tracks);
    let target_mb = target_mb_of(&req.target);
    let target_label = target_label_of(&req.target);
    let per_track_kbps = req.audio_bitrate_kbps.clamp(64, 320);
    let keep_tracks = target_mb.is_none() && plan.all_default && req.audio_tracks > 1;
    let audio_kbps: u32 = if keep_tracks {
        req.audio_tracks as u32 * per_track_kbps
    } else if plan.audible.is_empty() {
        0
    } else {
        per_track_kbps
    };
    let vf = effective_crop_filter(
        req.crop,
        req.target_aspect,
        req.source_width,
        req.source_height,
    );
    let mixgraph = audio_mix_filter(&plan);
    let n_tracks = req.audio_tracks;
    // Quality bitrate used for CRF-less encoders (smart-trim parts / Original).
    let src_video_kbps = (((req.source_size_bytes as f64 * 8.0 / src_dur / 1000.0)
        - audio_kbps as f64) as u32)
        .max(2_000);

    // ---- 1. Untouched Original: lossless remux (video + all audio copy) -----
    if target_mb.is_none() && !trimmed && vf.is_none() && plan.all_default && n_tracks > 0 {
        emit(
            on_progress,
            0.0,
            90.0,
            0.2,
            ExportStage::Finalizing,
            "Remuxing without re-encode",
        );
        let args: Vec<String> = vec![
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-stats".into(),
            "-stats_period".into(),
            "0.25".into(),
            "-i".into(),
            s(req.input.display()),
            "-map".into(),
            "0".into(),
            "-c".into(),
            "copy".into(),
            "-movflags".into(),
            "+faststart".into(),
            "-f".into(),
            "mp4".into(),
            s(req.output.display()),
        ];
        let res = run_ffmpeg(
            ffmpeg,
            &args,
            Some(dur),
            |f| {
                emit(
                    on_progress,
                    0.0,
                    90.0,
                    f,
                    ExportStage::Finalizing,
                    "Remuxing without re-encode",
                )
            },
            cancel,
        );
        if let Err(e) = res {
            let _ = std::fs::remove_file(&req.output);
            return Err(e);
        }
        let size_bytes = std::fs::metadata(&req.output)
            .map(|m| m.len())
            .map_err(|e| ClipError::Failed(format!("output missing: {e}")))?;
        emit(
            on_progress,
            100.0,
            0.0,
            0.0,
            ExportStage::Finalizing,
            "Done",
        );
        let est = ((size_bytes as f64 * 8.0 / dur / 1000.0) - audio_kbps as f64).max(0.0) as u32;
        return Ok(ExportOutcome {
            output: req.output.clone(),
            size_bytes,
            video_kbps: est,
            audio_kbps,
            passes: 0,
            mode: "remux",
            over_cap: false,
            target_label,
        });
    }

    // ---- 2. Smart-Trim hybrid (Original + trim, no crop): re-encode head/tail,
    //         stream-copy the middle, re-encode audio once over the whole seam.
    if target_mb.is_none()
        && trimmed
        && vf.is_none()
        && !keep_tracks
        && let Some(p) = plan_smart_trim(&req.keyframes, start, end)
    {
        match smart_trim_export(
            ffmpeg,
            req,
            &p,
            &enc,
            src_video_kbps,
            &mixgraph,
            per_track_kbps,
            audio_kbps,
            &target_label,
            on_progress,
            cancel,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(ClipError::Cancelled) => {
                let _ = std::fs::remove_file(&req.output);
                return Err(ClipError::Cancelled);
            }
            Err(e) => {
                eprintln!("smart-trim hybrid failed ({e}) — falling back to full re-encode");
                let _ = std::fs::remove_file(&req.output);
            }
        }
    }

    // ---- 3. Full frame-accurate re-encode -----------------------------------
    let mut vf_args: Vec<String> = Vec::new();
    if let Some(vf) = &vf {
        vf_args.push("-vf".into());
        vf_args.push(vf.clone());
    }
    let mut video_kbps: u32;
    let passes: u8;
    let mode: &'static str;
    let mut over_cap = false;

    match (target_mb, &enc) {
        (Some(mb), H264Encoder::Libx264) => {
            mode = "two-pass";
            let cap = target_bytes(mb);
            let mut kbps = target_bitrate_kbps(mb, dur, audio_kbps).max(100);
            let passlog = req.temp_dir.join(format!("pass_{}", std::process::id()));
            let passlog_s = s(passlog.display());
            let bases: [f32; 3] = [0.0, 70.0, 88.0];
            let spans: [f32; 3] = [70.0, 18.0, 12.0];
            let mut attempts = 0u8;
            loop {
                let base = bases[attempts.min(2) as usize];
                let span = spans[attempts.min(2) as usize];
                let mut p1 = base_input_args(start, dur, &req.input);
                p1.extend(["-map".into(), "0:v:0".into(), "-an".into()]);
                p1.extend(vf_args.iter().cloned());
                p1.extend(libx264_args(&[
                    "-b:v",
                    &format!("{kbps}k"),
                    "-pass",
                    "1",
                    "-passlogfile",
                    &passlog_s,
                ]));
                p1.extend(["-f".into(), "null".into(), "-".into()]);
                let d1 = format!("Video pass 1/2 · {kbps} kbps");
                if let Err(e) = run_ffmpeg(
                    ffmpeg,
                    &p1,
                    Some(dur),
                    |f| emit(on_progress, base, span * 0.45, f, ExportStage::Pass1, &d1),
                    cancel,
                ) {
                    remove_passlogs(&passlog);
                    let _ = std::fs::remove_file(&req.output);
                    return Err(e);
                }
                let mut p2 = base_input_args(start, dur, &req.input);
                p2.extend(audio_args(false, 0, &mixgraph));
                p2.extend(vf_args.iter().cloned());
                p2.extend(libx264_args(&[
                    "-b:v",
                    &format!("{kbps}k"),
                    "-pass",
                    "2",
                    "-passlogfile",
                    &passlog_s,
                ]));
                p2.extend(audio_encode_args(per_track_kbps));
                p2.push(s(req.output.display()));
                let d2 = format!("Video pass 2/2 · {kbps} kbps");
                if let Err(e) = run_ffmpeg(
                    ffmpeg,
                    &p2,
                    Some(dur),
                    |f| {
                        emit(
                            on_progress,
                            base + span * 0.45,
                            span * 0.55,
                            f,
                            ExportStage::Pass2,
                            &d2,
                        )
                    },
                    cancel,
                ) {
                    remove_passlogs(&passlog);
                    let _ = std::fs::remove_file(&req.output);
                    return Err(e);
                }
                let size = std::fs::metadata(&req.output).map(|m| m.len()).unwrap_or(0);
                attempts += 1;
                if !overshoots(size, cap) {
                    over_cap = false;
                    break;
                }
                if attempts >= 3 {
                    over_cap = true;
                    break;
                }
                kbps = retry_kbps(kbps);
                eprintln!(
                    "export: output {} B exceeds cap {cap} B — retrying at 0.88x ({kbps} kbps)",
                    size
                );
            }
            remove_passlogs(&passlog);
            video_kbps = kbps;
            passes = attempts * 2;
        }
        (Some(mb), H264Encoder::Hardware(enc_name)) => {
            // No libx264: constrained bitrate hardware encode + 0.88x retries.
            mode = "hw-bitrate";
            let cap = target_bytes(mb);
            let mut kbps = target_bitrate_kbps(mb, dur, audio_kbps).max(100);
            let bases: [f32; 4] = [0.0, 72.0, 86.0, 94.0];
            let spans: [f32; 4] = [72.0, 14.0, 8.0, 6.0];
            let mut attempts = 0u8;
            loop {
                let base = bases[attempts.min(3) as usize];
                let span = spans[attempts.min(3) as usize];
                let mut p = base_input_args(start, dur, &req.input);
                p.extend(audio_args(false, 0, &mixgraph));
                p.extend(vf_args.iter().cloned());
                p.extend(hw_video_args(enc_name, kbps));
                p.extend(audio_encode_args(per_track_kbps));
                p.push(s(req.output.display()));
                let detail = format!("Encoding ({enc_name}) · {kbps} kbps");
                if let Err(e) = run_ffmpeg(
                    ffmpeg,
                    &p,
                    Some(dur),
                    |f| emit(on_progress, base, span, f, ExportStage::Video, &detail),
                    cancel,
                ) {
                    let _ = std::fs::remove_file(&req.output);
                    return Err(e);
                }
                let size = std::fs::metadata(&req.output).map(|m| m.len()).unwrap_or(0);
                attempts += 1;
                if !overshoots(size, cap) {
                    over_cap = false;
                    break;
                }
                if attempts >= 4 {
                    over_cap = true;
                    break;
                }
                kbps = retry_kbps(kbps);
                eprintln!(
                    "export: output {} B exceeds cap {cap} B — retrying at 0.88x ({kbps} kbps)",
                    size
                );
                let _ = std::fs::remove_file(&req.output);
            }
            video_kbps = kbps;
            passes = attempts;
        }
        (None, enc) => {
            mode = "single-pass";
            let mut p = base_input_args(start, dur, &req.input);
            p.extend(audio_args(keep_tracks, n_tracks, &mixgraph));
            p.extend(vf_args.iter().cloned());
            match enc {
                H264Encoder::Libx264 => p.extend(libx264_args(&["-crf", "18"])),
                H264Encoder::Hardware(n) => {
                    p.extend(hw_video_args(n, (src_video_kbps as f64 * 1.05) as u32));
                }
            }
            p.extend(audio_encode_args(per_track_kbps));
            p.push(s(req.output.display()));
            if let Err(e) = run_ffmpeg(
                ffmpeg,
                &p,
                Some(dur),
                |f| {
                    emit(
                        on_progress,
                        0.0,
                        95.0,
                        f,
                        ExportStage::Video,
                        "Encoding video",
                    )
                },
                cancel,
            ) {
                let _ = std::fs::remove_file(&req.output);
                return Err(e);
            }
            let size = std::fs::metadata(&req.output).map(|m| m.len()).unwrap_or(0);
            video_kbps = ((size as f64 * 8.0 / dur / 1000.0) - audio_kbps as f64).max(0.0) as u32;
            passes = 1;
        }
    }

    let size_bytes = std::fs::metadata(&req.output)
        .map(|m| m.len())
        .map_err(|e| ClipError::Failed(format!("output missing: {e}")))?;
    if size_bytes == 0 {
        let _ = std::fs::remove_file(&req.output);
        return Err(ClipError::Failed("ffmpeg produced an empty file".into()));
    }
    emit(
        on_progress,
        100.0,
        0.0,
        0.0,
        ExportStage::Finalizing,
        "Done",
    );
    if mode == "hw-bitrate" {
        // Hardware encoders undershoot static content: report the real average.
        video_kbps = ((size_bytes as f64 * 8.0 / dur / 1000.0) - audio_kbps as f64).max(0.0) as u32;
    }
    video_kbps = video_kbps.max(1);
    Ok(ExportOutcome {
        output: req.output.clone(),
        size_bytes,
        video_kbps,
        audio_kbps,
        passes,
        mode,
        over_cap,
        target_label,
    })
}

#[allow(clippy::too_many_arguments)]
fn smart_trim_export(
    ffmpeg: &Path,
    req: &ExportRequest,
    plan: &crate::SmartTrimPlan,
    enc: &H264Encoder,
    quality_kbps: u32,
    mixgraph: &str,
    per_track_kbps: u32,
    audio_kbps: u32,
    target_label: &str,
    on_progress: &mut dyn FnMut(ExportProgress),
    cancel: &AtomicBool,
) -> Result<ExportOutcome, ClipError> {
    let id = std::process::id();
    let dir = &req.temp_dir;
    let head = dir.join(format!("st_head_{id}.ts"));
    let mid = dir.join(format!("st_mid_{id}.ts"));
    let tail = dir.join(format!("st_tail_{id}.ts"));
    let audio = dir.join(format!("st_audio_{id}.m4a"));
    let list = dir.join(format!("st_list_{id}.txt"));
    let parts = [&head, &mid, &tail, &audio, &list];
    let cleanup_all = |parts: &[&PathBuf]| {
        for p in parts {
            let _ = std::fs::remove_file(p);
        }
    };
    let (start, end) = (plan.head.0, plan.tail.1);
    let dur = end - start;

    if plan.head.1 - plan.head.0 > 0.01
        && let Err(e) = smart_trim_part(
            ffmpeg,
            &req.input,
            plan.head.0,
            plan.head.1,
            &head,
            enc,
            quality_kbps,
            cancel,
            |f| {
                emit(
                    on_progress,
                    0.0,
                    25.0,
                    f,
                    ExportStage::SmartTrim,
                    "Head re-encode",
                )
            },
        )
    {
        cleanup_all(&parts);
        return Err(e);
    }
    if plan.middle.1 - plan.middle.0 > 0.01 {
        emit(
            on_progress,
            25.0,
            5.0,
            0.0,
            ExportStage::SmartTrim,
            "Stream-copy middle",
        );
        let mut args = base_input_args(plan.middle.0, plan.middle.1 - plan.middle.0, &req.input);
        args.extend(
            ["-map", "0:v:0", "-an", "-c:v", "copy", "-f", "mpegts"]
                .iter()
                .map(|x| x.to_string()),
        );
        args.push(s(mid.display()));
        if let Err(e) = run_ffmpeg(ffmpeg, &args, None, |_| {}, cancel) {
            cleanup_all(&parts);
            return Err(e);
        }
    }
    if plan.tail.1 - plan.tail.0 > 0.01
        && let Err(e) = smart_trim_part(
            ffmpeg,
            &req.input,
            plan.tail.0,
            plan.tail.1,
            &tail,
            enc,
            quality_kbps,
            cancel,
            |f| {
                emit(
                    on_progress,
                    30.0,
                    25.0,
                    f,
                    ExportStage::SmartTrim,
                    "Tail re-encode",
                )
            },
        )
    {
        cleanup_all(&parts);
        return Err(e);
    }
    // Audio seam: re-encode the mixed track(s) over the whole [start, end).
    let mut audio_args = base_input_args(start, dur, &req.input);
    audio_args.extend(["-filter_complex".into(), mixgraph.to_string()]);
    audio_args.extend(
        [
            "-map",
            "[aout]",
            "-vn",
            "-c:a",
            "aac",
            "-b:a",
            &format!("{per_track_kbps}k"),
            "-ar",
            "48000",
            "-ac",
            "2",
            "-movflags",
            "+faststart",
        ]
        .iter()
        .map(|x| x.to_string()),
    );
    audio_args.push(s(audio.display()));
    if let Err(e) = run_ffmpeg(
        ffmpeg,
        &audio_args,
        Some(dur),
        |f| {
            emit(
                on_progress,
                55.0,
                20.0,
                f,
                ExportStage::Audio,
                "Audio seam (AAC)",
            )
        },
        cancel,
    ) {
        cleanup_all(&parts);
        return Err(e);
    }
    let mut list_body = String::new();
    for p in [&head, &mid, &tail] {
        if p.is_file() {
            let path = s(p.display()).replace('\\', "/");
            list_body.push_str(&format!("file '{path}'\n"));
        }
    }
    if list_body.is_empty() {
        cleanup_all(&parts);
        return Err(ClipError::Failed(
            "smart-trim produced no video parts".into(),
        ));
    }
    std::fs::File::create(&list)
        .and_then(|mut f| f.write_all(list_body.as_bytes()))
        .map_err(|e| ClipError::Failed(format!("concat list: {e}")))?;

    emit(
        on_progress,
        78.0,
        5.0,
        0.0,
        ExportStage::Finalizing,
        "Concat + faststart",
    );
    let final_args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        s(list.display()),
        "-i".into(),
        s(audio.display()),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "1:a:0".into(),
        "-c".into(),
        "copy".into(),
        "-movflags".into(),
        "+faststart".into(),
        "-f".into(),
        "mp4".into(),
        s(req.output.display()),
    ];
    let r = run_ffmpeg(ffmpeg, &final_args, None, |_| {}, cancel);
    cleanup_all(&parts);
    r?;
    let size_bytes = std::fs::metadata(&req.output)
        .map(|m| m.len())
        .map_err(|e| ClipError::Failed(format!("output missing: {e}")))?;
    if size_bytes == 0 {
        let _ = std::fs::remove_file(&req.output);
        return Err(ClipError::Failed(
            "smart-trim produced an empty file".into(),
        ));
    }
    emit(
        on_progress,
        100.0,
        0.0,
        0.0,
        ExportStage::Finalizing,
        "Done",
    );
    let video_kbps = ((size_bytes as f64 * 8.0 / dur / 1000.0) - audio_kbps as f64).max(1.0) as u32;
    Ok(ExportOutcome {
        output: req.output.clone(),
        size_bytes,
        video_kbps,
        audio_kbps,
        passes: 1,
        mode: "smart-trim",
        over_cap: false,
        target_label: target_label.to_string(),
    })
}
