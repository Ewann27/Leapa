// Typed mirror of the Rust `core-types` IPC DTOs. Keep in sync with
// crates/core-types/src/lib.rs.

export type MonitorId = number;

export type IpcCommand =
  | { StartBuffer: { monitor: MonitorId; mode: "Ram" | "Disk" | "Hybrid" } }
  | { StopBuffer }
  | { SaveBookmark: { seconds_before: number; seconds_after: number } }
  | { ExportClip: { clip_id: string; preset: "Original" | "DiscordCompress" | "Trimmed" } }
  | { SetHotkey: { action: string; combo: string } };

export type IpcEvent =
  | { BufferState: { recording: boolean; seconds_buffered: number } }
  | { ClipSaved: unknown }
  | { GameDetected: { exe: string; title: string } }
  | { EncoderFallback: { from: string; to: string; reason: string } }
  | { Error: { code: string; message: string } };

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
