// Typed mirror of the Rust `core-types` IPC DTOs. Keep in sync with
// crates/core-types/src/lib.rs.

export type MonitorId = number;

export type BufferMode = "Ram" | "Disk" | "Hybrid";

export type IpcCommand =
  | { StartBuffer: { monitor: MonitorId; mode: BufferMode } }
  | { StopBuffer }
  | { SaveBookmark: { seconds_before: number; seconds_after: number } }
  | { ExportClip: { clip_id: string; preset: "Original" | "DiscordCompress" | "Trimmed" } }
  | { SetHotkey: { action: string; combo: string } }
  | { SaveClip }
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

export type IpcEvent =
  | { BufferState: { recording: boolean; seconds_buffered: number } }
  | { ClipSaved: unknown }
  | { GameDetected: { exe: string; title: string } }
  | { EncoderFallback: { from: string; to: string; reason: string } }
  | { Error: { code: string; message: string } }
  | { Stats: DaemonStats }
  | { Snapshot: DaemonSnapshot };

export const ipc = {
  async startBuffer() {
    await invoke({ StartBuffer: { monitor: 0, mode: "Hybrid" } });
  },
  async stopBuffer() {
    await invoke({ StopBuffer: null });
  },
};

async function invoke(cmd: IpcCommand): Promise<void> {
  // Guarded so the scaffold renders without the Tauri runtime present.
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) {
    console.debug("ipc (no tauri):", cmd);
    return;
  }
  const { invoke: tauriInvoke } = await import("@tauri-apps/api/core");
  await tauriInvoke("dispatch", { cmd });
}
