import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  Check,
  Copy,
  Crop,
  Download,
  Loader2,
  Mic,
  Pause,
  Play,
  RotateCcw,
  Scissors,
  Volume2,
  X,
} from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import {
  copyClipToClipboard,
  formatMB,
  invokeCommand,
  type AudioTrackMix,
  type ClipAudioTrack,
  type ClipSummary,
  type CropRect,
  type DaemonSettings,
  type ExportTarget,
  type IpcEvent,
  type TrimRange,
} from "../ipc";
import type { DaemonLink } from "../lib/useDaemon";

type Toast = { id: number; text: string; kind: "success" | "warning" };

type Props = {
  link: DaemonLink;
  settings: DaemonSettings | null;
  clip: ClipSummary;
  lastEvent: { evt: IpcEvent; seq: number } | null;
  onBack: () => void;
};

type Box = { x: number; y: number; w: number; h: number };
type AspectId = "free" | "16:9" | "21:9" | "9:16" | "1:1";
type Mix = Record<number, { muted: boolean; solo: boolean; gain: number }>;
type TargetId = "Discord20" | "TenMb" | "FiftyMb" | "HundredMb" | "Original" | "SmartTrim" | "Custom";
type DragKind = "move" | "nw" | "ne" | "sw" | "se";

const ASPECTS: { id: AspectId; label: string; ratio: number | null }[] = [
  { id: "free", label: "Free", ratio: null },
  { id: "16:9", label: "16:9", ratio: 16 / 9 },
  { id: "21:9", label: "21:9 → 16:9", ratio: 21 / 9 },
  { id: "9:16", label: "9:16", ratio: 9 / 16 },
  { id: "1:1", label: "1:1", ratio: 1 },
];

const TARGETS: { id: TargetId; label: string; sub: string }[] = [
  { id: "Discord20", label: "Discord 20 MB", sub: "targets 19.0 MB" },
  { id: "TenMb", label: "10 MB", sub: "10.0 MB" },
  { id: "FiftyMb", label: "50 MB", sub: "50.0 MB" },
  { id: "HundredMb", label: "100 MB", sub: "100.0 MB" },
  { id: "Original", label: "Original", sub: "source bitrate" },
  { id: "SmartTrim", label: "Smart-Trim", sub: "fits 19.0 MB · auto-trim v2" },
  { id: "Custom", label: "Custom MB", sub: "your size" },
];

const SPEEDS = [1, 1.5, 2, 0.5];
const MIN_CROP = 32;

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
}

function fmt(sec: number): string {
  const s = Math.max(0, sec);
  const m = Math.floor(s / 60);
  const r = s - m * 60;
  return `${String(m).padStart(2, "0")}:${r.toFixed(1).padStart(4, "0")}`;
}

type ExportResult = {
  output_path: string;
  size_bytes: number;
  video_kbps: number;
  audio_kbps: number;
  passes: number;
  mode: string;
  over_cap: boolean;
  target_label: string;
};

/** Mirror of clip-processor::center_to_ratio (even dims, centered). */
function centerToRatio(box: Box, num: number, den: number): Box {
  const r = num / den;
  const w = box.w - (box.w % 2);
  const h = box.h - (box.h % 2);
  let nw: number;
  let nh: number;
  if (w / h > r) {
    nh = h;
    nw = Math.floor(nh * r) & ~1;
  } else {
    nw = w;
    nh = Math.floor(nw / r) & ~1;
  }
  const x = (box.x + Math.floor((w - nw) / 2)) & ~1;
  const y = (box.y + Math.floor((h - nh) / 2)) & ~1;
  return { x, y, w: Math.max(2, nw), h: Math.max(2, nh) };
}

function defaultMix(tracks: ClipAudioTrack[]): Mix {
  const m: Mix = {};
  for (const t of tracks) m[t.index] = { muted: false, solo: false, gain: 100 };
  return m;
}

function trackLabel(index: number, count: number): string {
  if (index === count - 1) return "Mic";
  return `App ${index + 1}`;
}

export function EditorView({ link, settings, clip, lastEvent, onBack }: Props) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const timelineRef = useRef<HTMLDivElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const toastTimer = useRef<number | null>(null);

  const [toast, setToast] = useState<Toast | null>(null);
  const [src, setSrc] = useState<string>("");
  const [dur, setDur] = useState(clip.duration_us > 0 ? clip.duration_us / 1e6 : 0);
  const [videoDims, setVideoDims] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [playing, setPlaying] = useState(false);
  const [current, setCurrent] = useState(0);
  const [speed, setSpeed] = useState(1);
  const [trimIn, setTrimIn] = useState(0);
  const [trimOut, setTrimOut] = useState(clip.duration_us > 0 ? clip.duration_us / 1e6 : 0);
  const [aspect, setAspect] = useState<AspectId>("free");
  const [crop, setCrop] = useState<Box>({ x: 0, y: 0, w: 0, h: 0 });
  const [tracks, setTracks] = useState<ClipAudioTrack[] | null>(null);
  const [tracksError, setTracksError] = useState<string | null>(null);
  const [mix, setMix] = useState<Mix>({});
  const [dragTrim, setDragTrim] = useState<"in" | "out" | null>(null);
  const [cropDrag, setCropDrag] = useState<{
    kind: DragKind;
    startX: number;
    startY: number;
    start: Box;
    boxW: number;
    boxH: number;
  } | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [targetId, setTargetId] = useState<TargetId>("Discord20");
  const [customMb, setCustomMb] = useState(19);
  const [exporting, setExporting] = useState(false);
  const [progress, setProgress] = useState<{ percent: number; stage: string; detail: string } | null>(
    null,
  );
  const [result, setResult] = useState<ExportResult | null>(null);
  const [canceling, setCanceling] = useState(false);
  const [copied, setCopied] = useState(false);

  const showToast = useCallback((text: string, kind: Toast["kind"] = "success") => {
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    setToast({ id: Date.now(), text, kind });
    toastTimer.current = window.setTimeout(() => setToast(null), 3200);
  }, []);
  useEffect(
    () => () => {
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
    },
    [],
  );

  const srcW = clip.width || videoDims.w || 0;
  const srcH = clip.height || videoDims.h || 0;
  const duration = Math.max(0.1, dur > 0 ? dur : clip.duration_us / 1e6 || 1);

  // Reset per clip + resolve asset URL + ask the daemon for MP4 track metadata.
  useEffect(() => {
    setDur(clip.duration_us > 0 ? clip.duration_us / 1e6 : 0);
    setTrimIn(0);
    setTrimOut(clip.duration_us > 0 ? clip.duration_us / 1e6 : 0);
    setCurrent(0);
    setPlaying(false);
    setSpeed(1);
    setAspect("free");
    setCrop({ x: 0, y: 0, w: 0, h: 0 });
    setTracks(null);
    setTracksError(null);
    setMix({});
    setExportOpen(false);
    setExporting(false);
    setProgress(null);
    setResult(null);
    setCanceling(false);
    setCopied(false);
    try {
      setSrc(convertFileSrc(clip.path));
    } catch {
      setSrc("");
    }
    if (link.connected) {
      void invokeCommand({ GetClipTracks: { clip_id: clip.id } }).catch(() => setTracksError("Daemon offline"));
    }
  }, [clip.id, clip.path, clip.duration_us, link.connected]);

  // Default crop = full frame once the source size is known.
  useEffect(() => {
    if (srcW > 0 && srcH > 0 && crop.w === 0) {
      setCrop({ x: 0, y: 0, w: srcW, h: srcH });
    }
  }, [srcW, srcH, crop.w]);
  // Trim out follows the probed duration if the clip summary had none.
  useEffect(() => {
    if (dur > 0 && trimOut === 0) setTrimOut(dur);
  }, [dur, trimOut]);

  useEffect(() => {
    const evt = lastEvent?.evt;
    if (!evt) return;
    if ("ClipTracks" in evt) {
      if (evt.ClipTracks.clip_id !== clip.id) return;
      setTracks(evt.ClipTracks.tracks);
      setMix(defaultMix(evt.ClipTracks.tracks));
      if (evt.ClipTracks.duration_us > 0) {
        const d = evt.ClipTracks.duration_us / 1e6;
        setDur((prev) => (prev > 0 ? prev : d));
      }
    } else if ("ExportPlanned" in evt) {
      if (evt.ExportPlanned.clip_id === clip.id) {
        setProgress((p) => p ?? { percent: 0, stage: "Preparing", detail: "Export accepted" });
      }
    } else if ("ExportProgress" in evt) {
      if (evt.ExportProgress.clip_id === clip.id) {
        setProgress({
          percent: evt.ExportProgress.percent,
          stage: evt.ExportProgress.stage,
          detail: evt.ExportProgress.detail,
        });
      }
    } else if ("ExportFinished" in evt) {
      if (evt.ExportFinished.clip_id === clip.id) {
        const e = evt.ExportFinished;
        setExporting(false);
        setCanceling(false);
        setProgress(null);
        setCopied(false);
        setResult({
          output_path: e.output_path,
          size_bytes: e.size_bytes,
          video_kbps: e.video_kbps,
          audio_kbps: e.audio_kbps,
          passes: e.passes,
          mode: e.mode,
          over_cap: e.over_cap,
          target_label: e.target_label,
        });
        showToast(`Export finished · ${formatMB(e.size_bytes)}`);
      }
    } else if ("ExportFailed" in evt) {
      if (evt.ExportFailed.clip_id === clip.id) {
        setExporting(false);
        setCanceling(false);
        setProgress(null);
        showToast(evt.ExportFailed.message, "warning");
      }
    } else if ("ExportCanceled" in evt) {
      if (evt.ExportCanceled.clip_id === clip.id) {
        setExporting(false);
        setCanceling(false);
        setProgress(null);
        showToast("Export cancelled");
      }
    } else if ("Error" in evt) {
      if (exporting) {
        setExporting(false);
        setProgress(null);
        setCanceling(false);
      }
      if (evt.Error.code.startsWith("clip_")) {
        setTracksError(evt.Error.message);
      }
      showToast(evt.Error.message, "warning");
    }
  }, [lastEvent, clip.id, exporting, showToast]);

  // Restrict playback to the trim range.
  useEffect(() => {
    const v = videoRef.current;
    if (!v || !playing) return;
    if (v.currentTime < trimIn - 0.02 || v.currentTime > trimOut + 0.02) {
      v.currentTime = trimIn;
      setCurrent(trimIn);
    }
  }, [trimIn, trimOut, playing]);

  function seekTo(sec: number) {
    const v = videoRef.current;
    const t = clamp(sec, 0, duration);
    if (v) v.currentTime = t;
    setCurrent(t);
  }

  function togglePlay() {
    const v = videoRef.current;
    if (!v) return;
    if (v.paused) {
      if (v.currentTime < trimIn || v.currentTime >= trimOut - 0.05) v.currentTime = trimIn;
      void v.play().catch(() => showToast("Playback is unavailable for this clip", "warning"));
    } else {
      v.pause();
    }
  }

  function cycleSpeed() {
    const next = SPEEDS[(SPEEDS.indexOf(speed) + 1) % SPEEDS.length];
    setSpeed(next);
    if (videoRef.current) videoRef.current.playbackRate = next;
  }

  // Trim handle dragging: live seek preview.
  useEffect(() => {
    if (!dragTrim) return;
    const onMove = (e: PointerEvent) => {
      const el = timelineRef.current;
      if (!el) return;
      const r = el.getBoundingClientRect();
      const sec = clamp(((e.clientX - r.left) / Math.max(1, r.width)) * duration, 0, duration);
      if (dragTrim === "in") {
        const v = Math.min(sec, trimOut - 0.2);
        setTrimIn(v);
        seekTo(v);
      } else {
        const v = Math.max(sec, trimIn + 0.2);
        setTrimOut(v);
        seekTo(v);
      }
    };
    const onUp = () => setDragTrim(null);
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
  }, [dragTrim, trimIn, trimOut, duration]);

  // Crop box dragging / resizing.
  useEffect(() => {
    if (!cropDrag || srcW <= 0 || srcH <= 0) return;
    const ratio = ASPECTS.find((a) => a.id === aspect)?.ratio ?? null;
    const onMove = (e: PointerEvent) => {
      const dx = ((e.clientX - cropDrag.startX) / Math.max(1, cropDrag.boxW)) * srcW;
      const dy = ((e.clientY - cropDrag.startY) / Math.max(1, cropDrag.boxH)) * srcH;
      const s = cropDrag.start;
      if (cropDrag.kind === "move") {
        setCrop({
          x: Math.round(clamp(s.x + dx, 0, srcW - s.w)),
          y: Math.round(clamp(s.y + dy, 0, srcH - s.h)),
          w: s.w,
          h: s.h,
        });
        return;
      }
      const k = cropDrag.kind;
      let l = s.x;
      let t = s.y;
      let r = s.x + s.w;
      let b = s.y + s.h;
      if (k.includes("w")) l = clamp(s.x + dx, 0, r - MIN_CROP);
      if (k.includes("e")) r = clamp(s.x + s.w + dx, l + MIN_CROP, srcW);
      if (k.includes("n")) t = clamp(s.y + dy, 0, b - MIN_CROP);
      if (k.includes("s")) b = clamp(s.y + s.h + dy, t + MIN_CROP, srcH);
      let w = r - l;
      let h = b - t;
      if (ratio) {
        const anchorX = k.includes("w") ? r : l;
        const anchorY = k.includes("n") ? b : t;
        const maxW = k.includes("w") ? anchorX : srcW - anchorX;
        const maxH = k.includes("n") ? anchorY : srcH - anchorY;
        if (w / h > ratio) h = w / ratio;
        else w = h * ratio;
        if (w > maxW) {
          w = maxW;
          h = w / ratio;
        }
        if (h > maxH) {
          h = maxH;
          w = h * ratio;
        }
        w = Math.max(MIN_CROP, w);
        h = Math.max(MIN_CROP, h);
        l = k.includes("w") ? anchorX - w : anchorX;
        t = k.includes("n") ? anchorY - h : anchorY;
        l = clamp(l, 0, srcW - w);
        t = clamp(t, 0, srcH - h);
        w = Math.min(w, srcW - l);
        h = Math.min(h, srcH - t);
      }
      setCrop({ x: Math.round(l), y: Math.round(t), w: Math.round(w), h: Math.round(h) });
    };
    const onUp = () => setCropDrag(null);
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
  }, [cropDrag, aspect, srcW, srcH]);

  function pickAspect(id: AspectId) {
    setAspect(id);
    const ratio = ASPECTS.find((a) => a.id === id)?.ratio ?? null;
    if (!ratio || srcW <= 0 || srcH <= 0) return;
    const cx = crop.w > 0 ? crop.x + crop.w / 2 : srcW / 2;
    const cy = crop.h > 0 ? crop.y + crop.h / 2 : srcH / 2;
    let w = Math.min(srcW, srcH * ratio);
    let h = w / ratio;
    w = Math.floor(w);
    h = Math.floor(h);
    setCrop({
      x: Math.round(clamp(cx - w / 2, 0, srcW - w)),
      y: Math.round(clamp(cy - h / 2, 0, srcH - h)),
      w,
      h,
    });
  }

  function resetCrop() {
    setAspect("free");
    setCrop({ x: 0, y: 0, w: srcW, h: srcH });
  }

  // ---- mix / export math ---------------------------------------------------
  const anySolo = useMemo(() => {
    if (!tracks) return false;
    return tracks.some((t) => {
      const m = mix[t.index];
      return !!m && m.solo && !m.muted && m.gain > 0;
    });
  }, [tracks, mix]);

  function effectiveAudible(t: ClipAudioTrack): boolean {
    const m = mix[t.index] ?? { muted: false, solo: false, gain: 100 };
    if (m.muted || m.gain <= 0) return false;
    return !anySolo || m.solo;
  }

  const perTrackKbps = settings?.audio_bitrate_kbps ?? 192;
  const activeTracks = tracks ? tracks.filter(effectiveAudible).length : 0;
  const trimDur = Math.max(0.1, trimOut - trimIn);
  const customClamped = clamp(customMb, 1, 4096);
  const targetMB: number | null =
    targetId === "Discord20" || targetId === "SmartTrim"
      ? 19.0
      : targetId === "TenMb"
        ? 10.0
        : targetId === "FiftyMb"
          ? 50.0
          : targetId === "HundredMb"
            ? 100.0
            : targetId === "Custom"
              ? customClamped
              : null;
  const audioKbps = activeTracks * perTrackKbps;
  const sourceKbps = (clip.size_bytes * 8) / Math.max(0.1, duration) / 1000;
  const totalKbps = targetMB !== null ? (targetMB * 1024 * 1024 * 8) / trimDur / 1000 : sourceKbps;
  const videoKbps = Math.max(300, Math.round(totalKbps - audioKbps));
  const fullCrop = crop.w === srcW && crop.h === srcH && crop.x === 0 && crop.y === 0;
  const aspectOut: [number, number] | null = aspect === "21:9" ? [16, 9] : null;
  const outCrop = aspect === "21:9" && crop.w > 0 ? centerToRatio(crop, 16, 9) : crop;

  async function submitExport() {
    if (exporting) return;
    const trim: TrimRange | null =
      trimIn <= 0.01 && trimOut >= duration - 0.01
        ? null
        : { start_us: Math.round(trimIn * 1e6), end_us: Math.round(trimOut * 1e6) };
    const cropPayload: CropRect | null =
      fullCrop && aspectOut === null ? null : { x: crop.x, y: crop.y, width: crop.w, height: crop.h };
    const audio: AudioTrackMix[] = (tracks ?? []).map((t) => {
      const m = mix[t.index] ?? { muted: false, solo: false, gain: 100 };
      return { index: t.index, muted: m.muted, solo: m.solo, gain_pct: m.gain };
    });
    const target: ExportTarget = targetId === "Custom" ? { Custom: { mb: customClamped } } : targetId;
    setResult(null);
    setProgress({ percent: 0, stage: "Preparing", detail: "Sending export command…" });
    setCanceling(false);
    setCopied(false);
    setExporting(true);
    try {
      await invokeCommand({
        ExportClip: {
          clip_id: clip.id,
          trim,
          crop: cropPayload,
          target_aspect: aspectOut,
          audio,
          target,
        },
      });
    } catch {
      setExporting(false);
      setProgress(null);
      showToast("Daemon offline — export not started", "warning");
    }
  }

  const pct = (v: number) => `${clamp((v / duration) * 100, 0, 100)}%`;

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-12 shrink-0 items-center justify-between gap-4 px-8">
        <div className="flex min-w-0 items-center gap-3">
          <button
            type="button"
            className="btn btn-ghost h-9 w-9 shrink-0 px-0"
            onClick={onBack}
            title="Back to Library"
            aria-label="Back to Library"
          >
            <ArrowLeft size={16} strokeWidth={1.8} />
          </button>
          <div className="min-w-0">
            <h1 className="truncate text-[18px] leading-none" title={clip.id}>
              {clip.id}
            </h1>
            <p className="mt-1.5 truncate text-[12px] leading-none text-muted tabular-nums">
              {fmt(duration)} · {formatMB(clip.size_bytes)}
              {srcW > 0 ? ` · ${srcW}×${srcH}` : ""} · {clip.audio_tracks} audio track
              {clip.audio_tracks === 1 ? "" : "s"}
            </p>
          </div>
        </div>
        <button
          type="button"
          className="btn btn-primary h-9 shrink-0 px-4"
          onClick={() => {
            setResult(null);
            setProgress(null);
            setCopied(false);
            setExportOpen(true);
          }}
          disabled={!link.connected || srcW <= 0}
        >
          <Download size={15} strokeWidth={1.8} />
          Export…
        </button>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-8 pb-8 pt-7">
        <div className="grid grid-cols-1 gap-4 xl:grid-cols-[minmax(0,1fr)_332px]">
          {/* ---- Preview + crop overlay ---- */}
          <div className="flex min-w-0 flex-col gap-4">
            <section className="card p-4">
              <div
                ref={stageRef}
                className="relative mx-auto w-full max-w-[880px] overflow-hidden rounded-[10px] bg-black"
                style={{ aspectRatio: srcW > 0 && srcH > 0 ? `${srcW} / ${srcH}` : "16 / 9" }}
              >
                {src ? (
                  <video
                    ref={videoRef}
                    src={src}
                    playsInline
                    preload="metadata"
                    className="absolute inset-0 h-full w-full object-contain"
                    onLoadedMetadata={(e) => {
                      const v = e.currentTarget;
                      if (v.videoWidth > 0) setVideoDims({ w: v.videoWidth, h: v.videoHeight });
                      if (Number.isFinite(v.duration) && v.duration > 0) {
                        setDur((d) => (d > 0 ? d : v.duration));
                      }
                    }}
                    onTimeUpdate={(e) => {
                      const v = e.currentTarget;
                      setCurrent(v.currentTime);
                      if (!v.paused && v.currentTime >= trimOut - 0.03) {
                        v.pause();
                        v.currentTime = trimIn;
                        setCurrent(trimIn);
                        setPlaying(false);
                      }
                    }}
                    onPlay={() => setPlaying(true)}
                    onPause={() => setPlaying(false)}
                    onEnded={() => {
                      setPlaying(false);
                      seekTo(trimIn);
                    }}
                  />
                ) : (
                  <div className="absolute inset-0 grid place-items-center text-[13px] text-muted">
                    Video preview needs the desktop shell.
                  </div>
                )}

                {/* Interactive crop box (source-pixel coordinates) */}
                {srcW > 0 && srcH > 0 && crop.w > 0 && (
                  <div
                    className="absolute border-2 border-[color:var(--c-accent)] shadow-[0_0_0_9999px_rgba(0,0,0,0.55)]"
                    style={{
                      left: `${(crop.x / srcW) * 100}%`,
                      top: `${(crop.y / srcH) * 100}%`,
                      width: `${(crop.w / srcW) * 100}%`,
                      height: `${(crop.h / srcH) * 100}%`,
                      cursor: "move",
                    }}
                    onPointerDown={(e) => {
                      if (e.button !== 0) return;
                      e.preventDefault();
                      const r = stageRef.current?.getBoundingClientRect();
                      if (!r) return;
                      setCropDrag({
                        kind: "move",
                        startX: e.clientX,
                        startY: e.clientY,
                        start: crop,
                        boxW: r.width,
                        boxH: r.height,
                      });
                    }}
                  >
                    {(["nw", "ne", "sw", "se"] as DragKind[]).map((k) => {
                      const pos: React.CSSProperties = {
                        position: "absolute",
                        width: 12,
                        height: 12,
                        borderRadius: 3,
                        background: "var(--c-accent)",
                        border: "1px solid rgba(255,255,255,0.85)",
                        cursor: k === "nw" || k === "se" ? "nwse-resize" : "nesw-resize",
                        ...(k.includes("n") ? { top: -7 } : { bottom: -7 }),
                        ...(k.includes("w") ? { left: -7 } : { right: -7 }),
                      };
                      return (
                        <span
                          key={k}
                          style={pos}
                          onPointerDown={(e) => {
                            if (e.button !== 0) return;
                            e.preventDefault();
                            e.stopPropagation();
                            const r = stageRef.current?.getBoundingClientRect();
                            if (!r) return;
                            setCropDrag({
                              kind: k,
                              startX: e.clientX,
                              startY: e.clientY,
                              start: crop,
                              boxW: r.width,
                              boxH: r.height,
                            });
                          }}
                        />
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Transport */}
              <div className="mx-auto mt-3 flex w-full max-w-[880px] items-center gap-3">
                <button
                  type="button"
                  className="btn btn-primary h-9 w-9 shrink-0 px-0"
                  onClick={togglePlay}
                  disabled={!src}
                  aria-label={playing ? "Pause" : "Play"}
                  title={playing ? "Pause" : "Play"}
                >
                  {playing ? <Pause size={15} strokeWidth={2} /> : <Play size={15} strokeWidth={2} />}
                </button>
                <span className="shrink-0 text-[12.5px] tabular-nums text-muted">
                  {fmt(current)} <span className="text-muted">/</span> {fmt(duration)}
                </span>
                <input
                  type="range"
                  aria-label="Seek"
                  className="range min-w-0 flex-1"
                  min={0}
                  max={duration}
                  step={0.01}
                  value={Math.min(current, duration)}
                  style={{ ["--pct" as string]: pct(current) }}
                  onChange={(e) => seekTo(Number(e.target.value))}
                />
                <button
                  type="button"
                  className="btn btn-ghost h-8 shrink-0 px-2.5 text-[12px] tabular-nums"
                  onClick={cycleSpeed}
                  title="Playback speed"
                >
                  {speed}×
                </button>
              </div>
            </section>

            {/* ---- Crop toolbar ---- */}
            <section className="card p-5">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex items-center gap-2 text-[13.5px] font-medium">
                  <Crop size={15} strokeWidth={1.8} className="text-muted" />
                  Crop
                </div>
                <div className="flex flex-wrap items-center gap-1.5" role="radiogroup" aria-label="Crop aspect">
                  {ASPECTS.map((a) => (
                    <button
                      key={a.id}
                      type="button"
                      role="radio"
                      aria-checked={aspect === a.id}
                      onClick={() => pickAspect(a.id)}
                      className={
                        "h-8 rounded-[8px] px-3 text-[12.5px] font-medium transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] " +
                        (aspect === a.id ? "bg-accent text-[color:var(--c-accent-ink)]" : "bg-panel text-muted hover:text-ink")
                      }
                    >
                      {a.label}
                    </button>
                  ))}
                </div>
              </div>
              <div className="mt-3 flex flex-wrap items-center justify-between gap-3 text-[12.5px]">
                <span className="tabular-nums text-muted">
                  x <span className="text-ink">{crop.x}</span> · y <span className="text-ink">{crop.y}</span> · w{" "}
                  <span className="text-ink">{crop.w}</span> · h <span className="text-ink">{crop.h}</span>
                  {fullCrop && <span className="ml-2">(full frame)</span>}
                </span>
                <button type="button" className="btn btn-ghost h-8 px-3 text-[12px]" onClick={resetCrop}>
                  <RotateCcw size={13} strokeWidth={1.8} />
                  Reset crop
                </button>
              </div>
            </section>

            {/* ---- Trim timeline ---- */}
            <section className="card p-5">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex items-center gap-2 text-[13.5px] font-medium">
                  <Scissors size={15} strokeWidth={1.8} className="text-muted" />
                  Trim
                </div>
                <span className="text-[12.5px] tabular-nums text-muted">
                  In <span className="text-ink">{fmt(trimIn)}</span> · Out{" "}
                  <span className="text-ink">{fmt(trimOut)}</span> · Selected{" "}
                  <span className="text-ink">{fmt(trimOut - trimIn)}</span>
                </span>
              </div>
              <div
                ref={timelineRef}
                className="relative mt-4 h-14 touch-none rounded-[10px] bg-panel select-none"
                onPointerDown={(e) => {
                  if (e.button !== 0) return;
                  const r = timelineRef.current?.getBoundingClientRect();
                  if (!r) return;
                  seekTo(clamp(((e.clientX - r.left) / Math.max(1, r.width)) * duration, 0, duration));
                }}
              >
                <div
                  className="pointer-events-none absolute inset-y-1 rounded-[7px] bg-accent-soft"
                  style={{ left: pct(trimIn), width: `calc(${pct(trimOut)} - ${pct(trimIn)})` }}
                />
                {(["in", "out"] as const).map((which) => {
                  const at = which === "in" ? trimIn : trimOut;
                  return (
                    <div
                      key={which}
                      role="slider"
                      aria-label={which === "in" ? "Trim in" : "Trim out"}
                      aria-valuemin={0}
                      aria-valuemax={duration}
                      aria-valuenow={at}
                      tabIndex={0}
                      className="absolute top-0 z-10 h-full w-[10px] -translate-x-1/2 cursor-ew-resize rounded-full bg-accent"
                      style={{ left: pct(at) }}
                      onPointerDown={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        setDragTrim(which);
                      }}
                      onKeyDown={(e) => {
                        const step = e.shiftKey ? 1 : 0.1;
                        if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
                          e.preventDefault();
                          const d = e.key === "ArrowLeft" ? -step : step;
                          if (which === "in") {
                            const v = clamp(trimIn + d, 0, trimOut - 0.2);
                            setTrimIn(v);
                            seekTo(v);
                          } else {
                            const v = clamp(trimOut + d, trimIn + 0.2, duration);
                            setTrimOut(v);
                            seekTo(v);
                          }
                        }
                      }}
                    >
                      <span className="pointer-events-none absolute top-1/2 left-1/2 h-5 w-[2px] -translate-x-1/2 -translate-y-1/2 rounded-full bg-[color:var(--c-accent-ink)]" />
                    </div>
                  );
                })}
                <div
                  className="pointer-events-none absolute top-0 bottom-0 z-20 w-[2px] -translate-x-1/2 bg-ink"
                  style={{ left: pct(current) }}
                />
              </div>
              <div className="mt-3 flex items-center justify-between text-[12px] text-muted">
                <span>Drag the handles — the preview snaps to each handle while you drag.</span>
                <button
                  type="button"
                  className="btn btn-ghost h-8 px-3 text-[12px]"
                  onClick={() => {
                    setTrimIn(0);
                    setTrimOut(duration);
                    seekTo(0);
                  }}
                >
                  <RotateCcw size={13} strokeWidth={1.8} />
                  Reset trim
                </button>
              </div>
            </section>
          </div>

          {/* ---- Audio mixer ---- */}
          <aside className="flex min-w-0 flex-col gap-4">
            <section className="card p-5">
              <div className="flex items-center gap-2 text-[13.5px] font-medium">
                <Mic size={15} strokeWidth={1.8} className="text-muted" />
                Audio mixer
              </div>
              <p className="mt-1 text-[12px] leading-relaxed text-muted">
                One row per recorded AAC track (apps first, microphone last).
              </p>

              {tracksError ? (
                <p className="mt-3 text-[12.5px] text-warning">{tracksError}</p>
              ) : tracks === null ? (
                <p className="mt-3 flex items-center gap-2 text-[12.5px] text-muted">
                  <Loader2 size={14} className="spinner" /> Reading audio tracks…
                </p>
              ) : tracks.length === 0 ? (
                <p className="mt-3 text-[12.5px] text-muted">No audio tracks in this clip.</p>
              ) : (
                <div className="mt-2 flex flex-col">
                  {tracks.map((t) => {
                    const m = mix[t.index] ?? { muted: false, solo: false, gain: 100 };
                    const silent = !effectiveAudible(t);
                    return (
                      <div key={t.index} className={"py-3 " + (silent ? "opacity-60" : "")}>
                        <div className="flex items-center justify-between gap-2">
                          <div className="min-w-0">
                            <div className="truncate text-[13px] font-medium">
                              {trackLabel(t.index, tracks.length)}
                              {silent && (
                                <span className="ml-2 rounded-full bg-panel px-1.5 py-0.5 text-[10.5px] font-normal text-muted">
                                  Silent
                                </span>
                              )}
                            </div>
                            <div className="mt-0.5 truncate text-[11.5px] text-muted tabular-nums">
                              {t.codec} · {Math.round(t.sample_rate / 100) / 10} kHz ·{" "}
                              {t.channels === 1 ? "mono" : "stereo"}
                            </div>
                          </div>
                          <div className="flex shrink-0 items-center gap-1">
                            <button
                              type="button"
                              className={
                                "h-7 w-7 rounded-[7px] text-[11.5px] font-semibold transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] " +
                                (m.muted ? "bg-accent text-[color:var(--c-accent-ink)]" : "bg-panel text-muted hover:text-ink")
                              }
                              title="Mute"
                              aria-pressed={m.muted}
                              onClick={() =>
                                setMix((prev) => ({ ...prev, [t.index]: { ...m, muted: !m.muted } }))
                              }
                            >
                              M
                            </button>
                            <button
                              type="button"
                              className={
                                "h-7 w-7 rounded-[7px] text-[11.5px] font-semibold transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] " +
                                (m.solo ? "bg-accent text-[color:var(--c-accent-ink)]" : "bg-panel text-muted hover:text-ink")
                              }
                              title="Solo"
                              aria-pressed={m.solo}
                              onClick={() =>
                                setMix((prev) => ({ ...prev, [t.index]: { ...m, solo: !m.solo } }))
                              }
                            >
                              S
                            </button>
                          </div>
                        </div>
                        <MixSlider
                          value={m.gain}
                          label={`${trackLabel(t.index, tracks.length)} volume`}
                          onCommit={(v) =>
                            setMix((prev) => ({ ...prev, [t.index]: { ...m, gain: v } }))
                          }
                        />
                      </div>
                    );
                  })}
                </div>
              )}

              <p className="mt-2 flex items-start gap-2 text-[11.5px] leading-relaxed text-muted">
                <Volume2 size={13} strokeWidth={1.8} className="mt-0.5 shrink-0" />
                WebView2 preview decodes the first audio track only — mute, solo and gain are applied by the
                exporter for every track.
              </p>
            </section>

            <section className="card p-5">
              <div className="text-[13.5px] font-medium">Plan summary</div>
              <dl className="mt-3 flex flex-col gap-2 text-[12.5px]">
                <div className="flex items-center justify-between gap-3">
                  <dt className="text-muted">Trim range</dt>
                  <dd className="tabular-nums">{fmt(trimDur)}</dd>
                </div>
                <div className="flex items-center justify-between gap-3">
                  <dt className="text-muted">Crop</dt>
                  <dd className="tabular-nums">
                    {fullCrop
                      ? "Full frame"
                      : aspectOut
                        ? `${outCrop.w}×${outCrop.h} (16:9)`
                        : `${crop.w}×${crop.h}`}
                  </dd>
                </div>
                <div className="flex items-center justify-between gap-3">
                  <dt className="text-muted">Active tracks</dt>
                  <dd className="tabular-nums">
                    {activeTracks}/{tracks?.length ?? 0}
                  </dd>
                </div>
                <div className="flex items-center justify-between gap-3">
                  <dt className="text-muted">Target</dt>
                  <dd className="tabular-nums">≈ {videoKbps.toLocaleString()} kbps video</dd>
                </div>
              </dl>
            </section>
          </aside>
        </div>
      </div>

      {/* ---- Export modal ---- */}
      {exportOpen && (
        <div
          className="overlay-in fixed inset-0 z-50 grid place-items-center bg-black/55 p-6"
          role="dialog"
          aria-modal="true"
          aria-label="Export clip"
          onPointerDown={(e) => {
            if (e.target === e.currentTarget && !exporting) setExportOpen(false);
          }}
        >
          <div className="modal-in w-full max-w-[520px] rounded-[16px] bg-surface p-6 shadow-2xl shadow-black/40">
            <div className="flex items-start justify-between gap-4">
              <div>
                <h2 className="font-display text-[17px] font-semibold">Export clip</h2>
                <p className="mt-1 text-[12.5px] text-muted">The plan is sent as a typed ExportClip command.</p>
              </div>
              <button
                type="button"
                className="btn btn-ghost h-8 w-8 px-0"
                onClick={() => setExportOpen(false)}
                disabled={exporting}
                aria-label="Close"
              >
                <X size={15} strokeWidth={1.8} />
              </button>
            </div>

            <dl className="mt-4 flex flex-col gap-2 rounded-[12px] bg-panel p-4 text-[12.5px]">
              <div className="flex items-center justify-between gap-3">
                <dt className="text-muted">Trim</dt>
                <dd className="tabular-nums">
                  {fmt(trimIn)} – {fmt(trimOut)} · {trimDur.toFixed(1)} s
                </dd>
              </div>
              <div className="flex items-center justify-between gap-3">
                <dt className="text-muted">Crop</dt>
                <dd className="tabular-nums">
                  {aspectOut
                    ? `${outCrop.w}×${outCrop.h} at (${outCrop.x}, ${outCrop.y}) · 16:9 from ${crop.w}×${crop.h}`
                    : fullCrop
                      ? "Full frame"
                      : `${crop.w}×${crop.h} at (${crop.x}, ${crop.y})`}
                </dd>
              </div>
              <div className="flex items-start justify-between gap-3">
                <dt className="shrink-0 text-muted">Audio</dt>
                <dd className="text-right tabular-nums">
                  {tracks && tracks.length > 0
                    ? tracks
                        .map((t) => {
                          const m = mix[t.index] ?? { muted: false, solo: false, gain: 100 };
                          const flags = [m.muted ? "muted" : null, m.solo ? "solo" : null].filter(Boolean);
                          return `${trackLabel(t.index, tracks.length)} ${m.gain}%${flags.length ? ` (${flags.join(", ")})` : ""}`;
                        })
                        .join(" · ")
                    : "No audio tracks"}
                </dd>
              </div>
            </dl>

            {result ? (
              <div className="mt-4">
                <div className="rounded-[12px] bg-panel p-4">
                  <div className="flex items-start gap-2.5">
                    <Check size={17} strokeWidth={2} className="mt-0.5 shrink-0 text-success" />
                    <div className="min-w-0">
                      <div className="font-display text-[14px] font-semibold">Export complete</div>
                      <div className="mt-0.5 truncate text-[12px] text-muted" title={result.output_path}>
                        {result.output_path.split(/[\\/]/).pop()}
                      </div>
                    </div>
                  </div>
                  <div className="mt-3 flex flex-wrap gap-2 text-[12px] tabular-nums text-muted">
                    <span className="rounded-full bg-surface px-2.5 py-1">{formatMB(result.size_bytes)}</span>
                    <span className="rounded-full bg-surface px-2.5 py-1">
                      {result.video_kbps.toLocaleString()} kbps video
                    </span>
                    <span className="rounded-full bg-surface px-2.5 py-1">{result.mode}</span>
                    <span className="rounded-full bg-surface px-2.5 py-1">{result.target_label}</span>
                  </div>
                  {result.over_cap && (
                    <p className="mt-2 text-[11.5px] text-warning">
                      The file is still slightly above the cap after 0.88× retries.
                    </p>
                  )}
                  <p className="mt-2 text-[11.5px] text-muted">
                    Saved into the clips folder and listed in Library.
                  </p>
                </div>
                <div className="mt-4 flex items-center justify-end gap-2">
                  <button
                    type="button"
                    className="btn btn-ghost h-10 px-4"
                    onClick={() => {
                      copyClipToClipboard(result.output_path)
                        .then(() => {
                          setCopied(true);
                          showToast("Copied — paste into Discord");
                        })
                        .catch(() => showToast("Clipboard copy failed", "warning"));
                    }}
                  >
                    {copied ? <Check size={15} strokeWidth={2} /> : <Copy size={15} strokeWidth={1.8} />}
                    {copied ? "Copied" : "Copy file"}
                  </button>
                  <button
                    type="button"
                    className="btn btn-primary h-10 px-5"
                    onClick={() => {
                      setExportOpen(false);
                      setResult(null);
                    }}
                  >
                    Done
                  </button>
                </div>
              </div>
            ) : exporting ? (
              <div className="mt-4 rounded-[12px] bg-panel p-4">
                <div className="flex items-center justify-between gap-3">
                  <span className="text-[12.5px] text-muted">{progress?.stage ?? "Preparing"}</span>
                  <span className="font-display text-[20px] font-semibold tabular-nums tracking-[-0.02em]">
                    {Math.round(progress?.percent ?? 0)}%
                  </span>
                </div>
                <div className="mt-3 h-1.5 w-full overflow-hidden rounded-full bg-surface">
                  <div
                    className="h-full rounded-full bg-accent transition-[width] duration-200 ease-out"
                    style={{ width: `${Math.max(0, Math.min(100, progress?.percent ?? 0))}%` }}
                  />
                </div>
                <p className="mt-2 truncate text-[11.5px] text-muted">
                  {progress?.detail ?? "Starting ffmpeg…"}
                </p>
                <div className="mt-4 flex items-center justify-end gap-2">
                  <button
                    type="button"
                    className="btn btn-ghost h-10 px-4"
                    disabled={canceling}
                    onClick={() => {
                      setCanceling(true);
                      void invokeCommand({ CancelExport: { clip_id: clip.id } }).catch(() => {
                        setCanceling(false);
                        showToast("Daemon offline", "warning");
                      });
                    }}
                  >
                    {canceling ? (
                      <Loader2 size={15} className="spinner" />
                    ) : (
                      <X size={15} strokeWidth={1.8} />
                    )}
                    {canceling ? "Cancelling…" : "Cancel export"}
                  </button>
                </div>
              </div>
            ) : (
              <>
                <div className="mt-4">
                  <div className="text-[12.5px] text-muted">Target size</div>
                  <div className="mt-2 grid grid-cols-2 gap-1.5">
                    {TARGETS.map((t) => {
                      const active = targetId === t.id;
                      return (
                        <button
                          key={t.id}
                          type="button"
                          aria-pressed={active}
                          onClick={() => setTargetId(t.id)}
                          className={
                            "rounded-[10px] px-3 py-2 text-left transition-[transform,background-color] duration-150 ease-out active:scale-[0.97] " +
                            (active ? "bg-accent text-[color:var(--c-accent-ink)]" : "bg-panel hover:bg-line")
                          }
                        >
                          <span className="block text-[12.5px] font-medium">{t.label}</span>
                          <span
                            className={
                              "mt-0.5 block text-[11px] " + (active ? "opacity-80" : "text-muted")
                            }
                          >
                            {t.sub}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                  {targetId === "Custom" && (
                    <div className="mt-2 flex items-center gap-2">
                      <input
                        type="number"
                        aria-label="Custom target size in MB"
                        className="field h-9 w-[110px] rounded-[10px] bg-panel px-3 text-right text-[13px] tabular-nums"
                        min={1}
                        max={4096}
                        step={1}
                        value={customMb}
                        onChange={(e) => setCustomMb(clamp(Number(e.target.value) || 1, 1, 4096))}
                      />
                      <span className="text-[12px] text-muted">MB target</span>
                    </div>
                  )}
                </div>

                <div className="mt-4 rounded-[12px] bg-panel p-4">
                  <div className="flex items-baseline justify-between gap-3">
                    <span className="text-[12.5px] text-muted">Estimated video bitrate</span>
                    <span className="font-display text-[20px] font-semibold tabular-nums tracking-[-0.02em]">
                      ≈ {videoKbps.toLocaleString()} kbps
                    </span>
                  </div>
                  <p className="mt-1.5 text-[11.5px] leading-relaxed text-muted tabular-nums">
                    {targetMB !== null
                      ? `${targetMB.toFixed(1)} MB target · ${trimDur.toFixed(1)} s · audio ${activeTracks}×${perTrackKbps} kbps`
                      : `Original quality · ${trimDur.toFixed(1)} s · audio ${activeTracks}×${perTrackKbps} kbps`}
                    {targetId === "SmartTrim" && " · 2-pass to 19.0 MB (auto quiet-trim lands in v2)"}
                    {targetId === "Discord20" && " · Discord limit 20 MB, 1 MB headroom"}
                  </p>
                </div>

                <div className="mt-5 flex items-center justify-end gap-2">
                  <button
                    type="button"
                    className="btn btn-ghost h-10 px-4"
                    onClick={() => setExportOpen(false)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    className="btn btn-primary h-10 px-5"
                    onClick={() => void submitExport()}
                  >
                    <Download size={15} strokeWidth={1.8} />
                    Export
                  </button>
                </div>
                <p className="mt-3 text-[11.5px] text-muted">
                  ffmpeg runs on a worker thread (on-demand only). If no bundled or PATH copy exists, the
                  first export downloads it with progress.
                </p>
              </>
            )}
          </div>
        </div>
      )}

      {toast && (
        <div
          key={toast.id}
          className="toast-in fixed bottom-6 right-6 z-[60] flex max-w-[420px] items-center gap-2.5 rounded-[12px] bg-panel px-4 py-3 text-[13px] text-ink shadow-xl shadow-black/30"
          role="status"
        >
          {toast.kind === "success" ? (
            <Check size={16} strokeWidth={2} className="shrink-0 text-success" />
          ) : (
            <X size={16} strokeWidth={2} className="shrink-0 text-warning" />
          )}
          <span className="min-w-0">{toast.text}</span>
        </div>
      )}
    </div>
  );
}

/** Minimal 0-200 % volume slider with the shared 1.12x thumb stretch. */
function MixSlider({
  value,
  label,
  onCommit,
}: {
  value: number;
  label: string;
  onCommit: (v: number) => void;
}) {
  const [drag, setDrag] = useState<number | null>(null);
  const shown = drag ?? value;
  const pct = clamp((shown / 200) *100, 0, 100);
  const commit = () => {
    if (drag !== null && drag !== value) onCommit(drag);
    setDrag(null);
  };
  return (
    <div className="mt-2 flex items-center gap-3">
      <input
        type="range"
        aria-label={label}
        className="range min-w-0 flex-1"
        min={0}
        max={200}
        step={5}
        value={shown}
        style={{ ["--pct" as string]: `${pct}%` }}
        onChange={(e) => setDrag(Number(e.target.value))}
        onPointerUp={commit}
        onKeyUp={commit}
        onBlur={commit}
      />
      <span className="w-11 shrink-0 text-right text-[12px] tabular-nums text-muted">{shown}%</span>
    </div>
  );
}
