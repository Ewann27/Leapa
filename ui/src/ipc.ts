// Typed mirror of the Rust `core-types` IPC DTOs. Keep in sync with
// crates/core-types/src/lib.rs. Commands/events use serde's default
// externally-tagged encoding: unit variants are bare strings ("SaveClip"),
// data variants are single-key objects ({ SaveBookmark: { ... } }).

export type MonitorId = number;

export type BufferMode = "Ram" | "Disk" | "Hybrid";

export type IpcCommand =
  | "SaveClip"
  | "StopBuffer"
  | { StartBuffer: { monitor: MonitorId; mode: BufferMode } }
  | { SaveBookmark: { seconds_before: number; seconds_after: number } }
  | { ExportClip: { clip_id: string; preset: "Original" | "DiscordCompress" | "Trimmed" } }
  | { SetHotkey: { action: string; combo: string } }
  | { SetReplayEnabled: { enabled: boolean } }
  | { SetDesktopCapture: { enabled: boolean } }
  | { SetGameCapture: { enabled: boolean } }
  | { SetMicMuted: { muted: boolean } }
  | { SetReplayDuration: { seconds: number } }
  | { SetBufferMode: { mode: BufferMode } };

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
};

export type DaemonSnapshot = {
  stats: DaemonStats;
  clips: ClipSummary[];
  settings: unknown;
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
  | { Stats: DaemonStats }
  | { Snapshot: DaemonSnapshot };

/** Mirrors `bridge::DaemonState` in src-tauri. */
export type DaemonStateDto = {
  connected: boolean;
  pipe: string;
  last_error: string | null;
  stats: DaemonStats | null;
  clips: ClipSummary[];
  settings: unknown;
  updated_at_ms: number;
};

export const DAEMON_EVENT = "leapa://event";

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
