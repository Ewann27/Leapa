// Typed mirror of the Rust `core-types` IPC DTOs. Keep in sync with
// crates/core-types/src/lib.rs. Commands/events use serde's default
// externally-tagged encoding: unit variants are bare strings ("SaveClip"),
// data variants are single-key objects ({ SaveBookmark: { ... } }).

export type MonitorId = number;

export type BufferMode = "Ram" | "Disk" | "Hybrid";

export type VideoCodec = "H264" | "Hevc" | "Av1";

export type FolderKind = "Clips" | "Temp";

export type HotkeyAction =
  | "SaveClip"
  | "DropBookmark"
  | "ToggleRecording"
  | "ToggleMic"
  | "QuickPanel"
  | "ToggleOverlay";

export type IpcCommand =
  | "SaveClip"
  | "StopBuffer"
  | "ListAudioSessions"
  | "ListOutputDevices"
  | "PickToastPosition"
  | "ListClips"
  | { StartBuffer: { monitor: MonitorId; mode: BufferMode } }
  | { SaveBookmark: { seconds_before: number; seconds_after: number } }
  | {
      ExportClip: {
        clip_id: string;
        trim: TrimRange | null;
        crop: CropRect | null;
        target_aspect: [number, number] | null;
        audio: AudioTrackMix[];
        target: ExportTarget;
      };
    }
  | { CancelExport: { clip_id: string } }
  | { SetStartWithWindows: { enabled: boolean } }
  | { PinClip: { clip_id: string; pinned: boolean } }
  | { DeleteClip: { clip_id: string } }
  | { OpenClipFolder: { clip_id: string | null } }
  | { GetClipTracks: { clip_id: string } }
  | { SetHotkey: { action: HotkeyAction; combo: string } }
  | { SetReplayEnabled: { enabled: boolean } }
  | { SetDesktopCapture: { enabled: boolean } }
  | { SetGameCapture: { enabled: boolean } }
  | { SetMicMuted: { muted: boolean } }
  | { SetReplayDuration: { seconds: number } }
  | { SetBufferMode: { mode: BufferMode } }
  | { SetMonitor: { monitor: number } }
  | { SetResolution: { width: number; height: number } }
  | { SetFps: { fps: number } }
  | { SetBitrate: { kbps: number } }
  | { SetCodec: { codec: VideoCodec } }
  | { SetCaptureCursor: { enabled: boolean } }
  | { SetRamCap: { mb: number } }
  | { SetQuotaGb: { gb: number } }
  | { PickFolder: { kind: FolderKind } }
  | { SetMicGain: { pct: number } }
  | { SetOutputDevice: { id: string } }
  | { SetAudioBitrate: { kbps: number } }
  | { SetIncludeOtherApps: { enabled: boolean } }
  | { SetChimeOnSave: { enabled: boolean } }
  | { SetTheme: { theme_id: string } };

export type DaemonStats = {
  replay_enabled: boolean;
  desktop_capture: boolean;
  game_capture: boolean;
  mic_muted: boolean;
  replay_duration_secs: number;
  buffer_mode: BufferMode;
  fps: number;
  segments: number;
  buffered_seconds: number;
  buffer_bytes: number;
  app_memory_bytes: number;
  clips_count: number;
  clips_bytes: number;
  webview2_children: number;
  encoder: string;
  audio_tracks: string[];
};

export type ClipSummary = {
  id: string;
  path: string;
  size_bytes: number;
  pinned: boolean;
  bookmarked: boolean;
  duration_us: number;
  created_unix_ms: number;
  width: number;
  height: number;
  audio_tracks: number;
};

export type TrimRange = { start_us: number; end_us: number };
export type CropRect = { x: number; y: number; width: number; height: number };
export type AudioTrackMix = { index: number; muted: boolean; solo: boolean; gain_pct: number };
export type ExportTarget =
  | "Discord20"
  | "TenMb"
  | "FiftyMb"
  | "HundredMb"
  | "Original"
  | "SmartTrim"
  | { Custom: { mb: number } };

export type ClipAudioTrack = {
  index: number;
  codec: string;
  sample_rate: number;
  channels: number;
  duration_ms: number;
  bytes: number;
};

export type HotkeyStatus = {
  action: HotkeyAction;
  combo: string;
  ok: boolean;
  detail: string;
};

export type AudioSessionInfo = {
  name: string;
  process_name: string;
  pid: number;
  root_pid: number;
  is_system_sounds: boolean;
};

export type OutputDeviceInfo = {
  id: string;
  name: string;
  is_default: boolean;
};

export type EncoderCapsDto = {
  h264: boolean;
  hevc: boolean;
  av1: boolean;
  any_hardware: boolean;
};

export type Hotkeys = {
  save_clip: string;
  bookmark: string;
  toggle_replay: string;
  toggle_mic: string;
  quick_panel: string;
};

export type ToastPlacement = {
  anchor: string;
  x: number;
  y: number;
  monitor: number;
};

export type MonitorInfoDto = { index: number; label: string };

/** Mirrors `app_daemon::config::Config` (config.json) + injected monitor labels. */
export type DaemonSettings = {
  version: number;
  replay_duration_secs: number;
  replay_enabled: boolean;
  desktop_capture: boolean;
  game_capture: boolean;
  monitor: number;
  resolution: [number, number] | null;
  fps: number;
  bitrate_kbps: number;
  codec: VideoCodec;
  gop_seconds: number;
  buffer_mode: BufferMode;
  ram_cap_mb: number;
  clips_dir: string;
  temp_dir: string;
  quota_gb: number;
  mic_on: boolean;
  mic_gain_pct: number;
  audio_bitrate_kbps: number;
  hotkeys: Hotkeys;
  toast_placement: ToastPlacement;
  theme_id: string;
  pinned_clips: string[];
  chime_on_save: boolean;
  capture_cursor: boolean;
  output_device_id: string;
  include_other_apps: boolean;
  start_with_windows: boolean;
  monitors?: MonitorInfoDto[];
};

export type DaemonSnapshot = {
  stats: DaemonStats;
  clips: ClipSummary[];
  settings: DaemonSettings;
  hotkey_status: HotkeyStatus[];
};

export type ClipMetadata = {
  id: string;
  created_unix_ms: number;
  range: { start_us: number; end_us: number };
  file_path: string;
  size_bytes: number;
  event?: string;
};

export type IpcEvent =
  | { BufferState: { recording: boolean; seconds_buffered: number } }
  | { ClipSaved: ClipMetadata }
  | { GameDetected: { exe: string; title: string } }
  | { EncoderFallback: { from: string; to: string; reason: string } }
  | { Error: { code: string; message: string } }
  | { AudioSessions: AudioSessionInfo[] }
  | { OutputDevices: OutputDeviceInfo[] }
  | { FolderPicked: { kind: FolderKind; path: string | null } }
  | { ToastPlacementPicked: { confirmed: boolean; anchor: string } }
  | { Clips: ClipSummary[] }
  | {
      ClipTracks: {
        clip_id: string;
        duration_us: number;
        width: number;
        height: number;
        tracks: ClipAudioTrack[];
      };
    }
  | { ClipDeleted: { clip_id: string } }
  | { ExportPlanned: { clip_id: string; target_label: string; video_kbps: number; note: string } }
  | { ExportProgress: { clip_id: string; percent: number; stage: string; detail: string } }
  | {
      ExportFinished: {
        clip_id: string;
        output_path: string;
        size_bytes: number;
        video_kbps: number;
        audio_kbps: number;
        passes: number;
        mode: string;
        over_cap: boolean;
        target_label: string;
      };
    }
  | { ExportFailed: { clip_id: string; message: string } }
  | { ExportCanceled: { clip_id: string } }
  | { Stats: DaemonStats }
  | { Snapshot: DaemonSnapshot };

/** Mirrors `bridge::DaemonState` in src-tauri. */
export type DaemonStateDto = {
  connected: boolean;
  pipe: string;
  last_error: string | null;
  stats: DaemonStats | null;
  clips: ClipSummary[];
  settings: DaemonSettings | null;
  hotkey_status: HotkeyStatus[];
  updated_at_ms: number;
};

export const DAEMON_EVENT = "leapa://event";
export const AAC_BITRATES = [96, 128, 160, 192] as const;

function hasTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Send one typed command to the daemon through the Tauri shell bridge. */
export async function invokeCommand(cmd: IpcCommand): Promise<void> {
  if (!hasTauri()) {
    console.debug("ipc (no tauri):", cmd);
    return;
  }
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("dispatch", { cmd });
}

/** Latest cached link + daemon state from the shell. */
export async function fetchDaemonState(): Promise<DaemonStateDto | null> {
  if (!hasTauri()) return null;
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<DaemonStateDto>("daemon_state");
}

/** Hardware encoder capabilities (H.264 / HEVC / AV1) for the codec selector. */
export async function fetchEncoderCaps(): Promise<EncoderCapsDto | null> {
  if (!hasTauri()) return null;
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<EncoderCapsDto>("encoder_caps");
}

/** Media Foundation frame grab as a PNG data URL (falls back to a poster in UI). */
export async function clipThumbnail(path: string, maxW = 320): Promise<string> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<string>("clip_thumbnail", { path, maxW });
}

/** Put the clip on the OS clipboard as CF_HDROP (File Explorer / Discord paste). */
export async function copyClipToClipboard(path: string): Promise<void> {
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("copy_clip_to_clipboard", { path });
}

/** Subscribe to every daemon `IpcEvent` forwarded by the shell. */
export async function listenDaemonEvents(
  cb: (evt: IpcEvent) => void,
): Promise<() => void> {
  if (!hasTauri()) return () => {};
  const { listen } = await import("@tauri-apps/api/event");
  return listen<IpcEvent>(DAEMON_EVENT, (e) => cb(e.payload));
}

export const ipc = {
  saveClip: () => invokeCommand("SaveClip"),
  dropBookmark: () => invokeCommand({ SaveBookmark: { seconds_before: 0, seconds_after: 0 } }),
  startBuffer: () => invokeCommand({ StartBuffer: { monitor: 0, mode: "Hybrid" } }),
  stopBuffer: () => invokeCommand("StopBuffer"),
};

export function formatMB(bytes: number): string {
  const mb = bytes / (1024 * 1024);
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${mb.toFixed(mb >= 100 ? 0 : 1)} MB`;
}

export function formatClock(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  const m = Math.floor(s / 60);
  return `${String(m).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
}
