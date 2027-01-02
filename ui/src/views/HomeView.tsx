import { useCallback, useEffect, useRef, useState } from "react";
import {
  Bookmark,
  Check,
  CircleAlert,
  Clock3,
  Cpu,
  Gauge,
  HardDrive,
  Layers,
  Loader2,
  Mic,
  MonitorSmartphone,
  Save,
  X,
} from "lucide-react";
import {
  formatClock,
  formatMB,
  ipc,
  type ClipSummary,
  type DaemonStats,
} from "../ipc";
import type { DaemonLink } from "../lib/useDaemon";
import { useEventFeed, type DaemonEventRecord } from "../lib/events";

type Toast = { id: number; text: string; kind: "success" | "warning" };

type Props = {
  link: DaemonLink;
  stats: DaemonStats | null;
  clips: ClipSummary[];
  events: DaemonEventRecord[];
};

function fileName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

export function HomeView({ link, stats, clips, events }: Props) {
  const [saving, setSaving] = useState<"save" | "bookmark" | null>(null);
  const [toast, setToast] = useState<Toast | null>(null);
  const toastTimer = useRef<number | null>(null);
  const saveTimer = useRef<number | null>(null);

  const showToast = useCallback((text: string, kind: Toast["kind"] = "success") => {
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    setToast({ id: Date.now(), text, kind });
    toastTimer.current = window.setTimeout(() => setToast(null), 2800);
  }, []);

  useEffect(
    () => () => {
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
      if (saveTimer.current) window.clearTimeout(saveTimer.current);
    },
    [],
  );

  // React to live daemon events forwarded by the shell (drains every event).
  useEventFeed(events, (evt) => {
    if ("ClipSaved" in evt) {
      const m = evt.ClipSaved;
      const secs = (m.range.end_us - m.range.start_us) / 1_000_000;
      if (saveTimer.current) window.clearTimeout(saveTimer.current);
      setSaving(null);
      showToast(`Clip saved · ${formatClock(secs)}`);
    } else if ("EncoderFallback" in evt) {
      showToast(`Encoder warning · ${evt.EncoderFallback.reason}`, "warning");
    } else if ("Error" in evt) {
      showToast(evt.Error.message, "warning");
    }
  });

  const connected = link.connected;
  const buffered = stats?.buffered_seconds ?? 0;
  const windowSecs = stats?.replay_duration_secs ?? 12;
  const pct = Math.max(0, Math.min(100, (buffered / Math.max(1, windowSecs)) * 100));
  const fps = stats ? stats.fps : 0;
  const encoder = stats?.encoder ?? "—";
  const software = encoder.toLowerCase().includes("software");
  const tracks = stats?.audio_tracks ?? [];
  const webview2 = stats?.webview2_children ?? 0;
  const clipsBytes = stats?.clips_bytes ?? clips.reduce((a, c) => a + c.size_bytes, 0);
  const latest = clips.slice(0, 3);
  const busy = saving !== null;

  async function onSave() {
    if (!connected || busy) return;
    setSaving("save");
    try {
      await ipc.saveClip();
    } catch {
      setSaving(null);
      showToast("Daemon offline — clip not saved", "warning");
      return;
    }
    // Pending state clears on the ClipSaved event, or falls back after 8 s.
    saveTimer.current = window.setTimeout(() => {
      setSaving((cur) => (cur === "save" ? null : cur));
    }, 8000);
  }

  async function onBookmark() {
    if (!connected || busy) return;
    setSaving("bookmark");
    try {
      await ipc.dropBookmark();
    } catch {
      setSaving(null);
      showToast("Daemon offline — bookmark not added", "warning");
      return;
    }
    window.setTimeout(() => {
      setSaving((cur) => (cur === "bookmark" ? null : cur));
      showToast("Bookmark added");
    }, 450);
  }

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      {/* Header: fixed 48 px row; main supplies the 28 px top padding. */}
      <header className="flex h-12 shrink-0 items-center justify-between gap-6 px-8">
        <div className="flex min-w-0 flex-col justify-center">
          <h1 className="text-[22px] leading-none">Live</h1>
          <p className="mt-2 truncate text-[12.5px] leading-none text-muted">
            {connected && stats
              ? stats.replay_enabled
                ? `Buffering the last ${windowSecs} s into ${stats.buffer_mode}.`
                : "Replay is paused."
              : "Waiting for leapa-daemon."}
          </p>
        </div>
        <div className="flex items-center gap-3">
          <button
            type="button"
            className="btn btn-ghost w-[132px]"
            onClick={() => void onBookmark()}
            disabled={!connected || busy}
            title="Drop a bookmark at the current moment (Ctrl+Alt+B)"
          >
            {saving === "bookmark" ? (
              <Loader2 size={16} strokeWidth={1.8} className="spinner" />
            ) : (
              <Bookmark size={16} strokeWidth={1.8} />
            )}
            Bookmark
          </button>
          <button
            type="button"
            className="btn btn-primary w-[128px]"
            onClick={() => void onSave()}
            disabled={!connected || busy}
            title="Save the replay buffer as a clip (Ctrl+Alt+S)"
          >
            {saving === "save" ? (
              <Loader2 size={16} strokeWidth={1.8} className="spinner" />
            ) : (
              <Save size={16} strokeWidth={1.8} />
            )}
            {saving === "save" ? "Saving…" : "Save clip"}
          </button>
        </div>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-8 pb-8 pt-7">
        {!connected && (
          <div className="card mb-4 flex items-start gap-3 p-5">
            <MonitorSmartphone size={18} strokeWidth={1.8} className="mt-0.5 text-warning" />
            <div>
              <div className="font-display text-[14px] font-semibold">Daemon offline</div>
              <p className="mt-1 text-[13px] leading-relaxed text-muted">
                Start <span className="text-ink">leapa-daemon</span> to begin buffering. This window
                reconnects on its own over the local pipe.
              </p>
            </div>
          </div>
        )}

        {/* Replay buffer */}
        <section className="card p-5">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-[13px] text-muted">
              <Clock3 size={15} strokeWidth={1.8} />
              Replay buffer
            </div>
            <span className="rounded-full bg-panel px-2.5 py-1 text-[11.5px] text-muted">
              {stats?.buffer_mode ?? "—"}
            </span>
          </div>
          <div className="mt-3 flex items-baseline gap-2">
            <span className="font-display text-[34px] font-semibold leading-none tracking-[-0.03em]">
              {buffered.toFixed(1)} s
            </span>
            <span className="text-[13px] text-muted">/ {windowSecs} s window</span>
          </div>
          <div className="mt-5 h-1.5 w-full overflow-hidden rounded-full bg-panel">
            <div
              className="h-full rounded-full bg-accent transition-[width] duration-500 ease-out"
              style={{ width: `${pct}%` }}
            />
          </div>
          <div className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12px] text-muted">
            <span className="flex items-center gap-1.5">
              <Layers size={13} strokeWidth={1.8} />
              {stats?.segments ?? 0} segments
            </span>
            <span title="Daemon process working set (code + frame pools + app cost)">
              App ≈ {formatMB(stats?.app_memory_bytes ?? 0)}
            </span>
            <span className="flex items-center gap-1.5" title="Replay ring (RAM segments + audio sidecars)">
              <HardDrive size={13} strokeWidth={1.8} />+ Replay buffer ≈{" "}
              {formatMB(stats?.buffer_bytes ?? 0)}
            </span>
            <span>{clips.length} clips · {formatMB(clipsBytes)}</span>
          </div>
          <p className="mt-2 text-[11.5px] leading-relaxed text-muted">
            Memory is app overhead plus the replay buffer — the buffer is the rolling
            {` ${windowSecs} s `}video ring, not a leak. Saving a clip never increases it.
          </p>
        </section>

        {/* Live metrics */}
        <section className="mt-4 grid grid-cols-2 gap-4 xl:grid-cols-4">
          <Metric
            icon={<Cpu size={15} strokeWidth={1.8} />}
            label="GPU encoder"
            value={encoder}
            hint={
              stats
                ? software
                  ? "Software fallback"
                  : "Hardware encode"
                : "Not connected"
            }
            dot={stats ? (software ? "warning" : "success") : "muted"}
          />
          <Metric
            icon={<Gauge size={15} strokeWidth={1.8} />}
            label="Frame rate"
            value={`${fps.toFixed(1)}`}
            unit="fps"
            hint={stats?.replay_enabled ? "Capturing" : stats ? "Replay paused" : "Not connected"}
          />
          <div className="card p-5">
            <div className="flex items-center gap-2 text-[12.5px] text-muted">
              <Mic size={15} strokeWidth={1.8} />
              Active audio tracks
            </div>
            {tracks.length > 0 ? (
              <div className="mt-3 flex flex-wrap gap-1.5">
                {tracks.map((t) => (
                  <span
                    key={t}
                    className="rounded-full bg-accent-soft px-2.5 py-1 text-[12px] text-ink"
                  >
                    {t}
                  </span>
                ))}
              </div>
            ) : (
              <div className="mt-3 text-[13px] text-muted">No tracks</div>
            )}
            <div className="mt-3 text-[12px] text-muted">
              {stats ? (stats.mic_muted ? "Microphone muted" : "Microphone live") : "Not connected"}
            </div>
          </div>
          <Metric
            icon={<MonitorSmartphone size={15} strokeWidth={1.8} />}
            label="WebView2 processes"
            value={`${webview2}`}
            unit="daemon child"
            hint="Stays zero while the UI is closed"
            dot={webview2 === 0 ? "success" : "warning"}
          />
        </section>

        {/* Recent clips preview */}
        <section className="card mt-4 p-5">
          <div className="flex items-center justify-between">
            <div className="text-[13px] text-muted">Recent clips</div>
            <span className="text-[12px] text-muted">
              {clips.length} saved · {formatMB(clipsBytes)}
            </span>
          </div>
          {latest.length === 0 ? (
            <p className="mt-3 text-[13px] text-muted">
              No clips yet — press <span className="text-ink">Save clip</span> or hit Ctrl+Alt+S.
            </p>
          ) : (
            <ul className="mt-3 divide-y divide-line">
              {latest.map((c) => (
                <li key={c.id} className="flex items-center justify-between gap-4 py-2.5 first:pt-0 last:pb-0">
                  <span className="flex min-w-0 items-center gap-2 text-[13px]">
                    <span className="truncate">{fileName(c.path)}</span>
                    {c.pinned && (
                      <span className="rounded-full bg-accent-soft px-2 py-0.5 text-[11px] text-ink">
                        Bookmarked
                      </span>
                    )}
                  </span>
                  <span className="shrink-0 text-[12.5px] text-muted">{formatMB(c.size_bytes)}</span>
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>

      {toast && (
        <div
          key={toast.id}
          className="toast-in fixed bottom-6 right-6 z-40 flex items-center gap-2.5 rounded-[12px] bg-panel px-4 py-3 text-[13px] text-ink shadow-xl shadow-black/30"
          role="status"
        >
          {toast.kind === "success" ? (
            <Check size={16} strokeWidth={2} className="text-success" />
          ) : (
            <X size={16} strokeWidth={2} className="text-warning" />
          )}
          {toast.text}
        </div>
      )}
    </div>
  );
}

function Metric({
  icon,
  label,
  value,
  unit,
  hint,
  dot,
}: {
  icon: React.ReactNode;
  label: string;
  value: string;
  unit?: string;
  hint?: string;
  dot?: "success" | "warning" | "muted";
}) {
  return (
    <div className="card p-5">
      <div className="flex items-center gap-2 text-[12.5px] text-muted">
        {icon}
        {label}
      </div>
      <div className="mt-2.5 flex items-center gap-2">
        {dot && (
          <span
            className={
              "h-2 w-2 shrink-0 rounded-full " +
              (dot === "success" ? "bg-success" : dot === "warning" ? "bg-warning" : "bg-muted")
            }
          />
        )}
        <span className="truncate font-display text-[19px] font-semibold tracking-[-0.02em]">
          {value}
        </span>
        {unit && <span className="text-[12px] text-muted">{unit}</span>}
      </div>
      {hint && (
        <div className="mt-2 flex items-center gap-1.5 text-[12px] text-muted">
          {dot === "warning" && <CircleAlert size={12} strokeWidth={1.8} className="text-warning" />}
          {hint}
        </div>
      )}
    </div>
  );
}
