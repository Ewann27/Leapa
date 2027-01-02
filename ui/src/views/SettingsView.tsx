import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Ban,
  Check,
  CircleAlert,
  Folder,
  HardDrive,
  Info,
  Keyboard,
  Loader2,
  Mic,
  Monitor,
  Palette,
  RefreshCw,
  ShieldCheck,
  SlidersHorizontal,
  X,
} from "lucide-react";
import {
  AAC_BITRATES,
  fetchEncoderCaps,
  invokeCommand,
  type AudioSessionInfo,
  type BufferMode,
  type DaemonSettings,
  type DaemonStats,
  type EncoderCapsDto,
  type FolderKind,
  type HotkeyAction,
  type HotkeyStatus,
  type IpcCommand,
  type OutputDeviceInfo,
  type VideoCodec,
} from "../ipc";
import type { DaemonLink } from "../lib/useDaemon";
import { useEventFeed, type DaemonEventRecord } from "../lib/events";
import { applyTheme, THEMES, type ThemeId } from "../lib/theme";
import {
  Card,
  Dropdown,
  HotkeyButton,
  NumberField,
  Pill,
  Row,
  Segmented,
  Slider,
  Toggle,
  type PillKind,
} from "../components/Controls";

type TabId = "capture" | "storage" | "audio" | "hotkeys" | "themes";

const TABS: { id: TabId; label: string; icon: typeof SlidersHorizontal }[] = [
  { id: "capture", label: "Capture & Quality", icon: SlidersHorizontal },
  { id: "storage", label: "Storage & Buffer", icon: HardDrive },
  { id: "audio", label: "Audio", icon: Mic },
  { id: "hotkeys", label: "Hotkeys & Overlay", icon: Keyboard },
  { id: "themes", label: "Themes & Appearance", icon: Palette },
];

type Toast = { id: number; text: string; kind: "success" | "warning" };

type Props = {
  link: DaemonLink;
  stats: DaemonStats | null;
  settings: DaemonSettings | null;
  hotkeyStatus: HotkeyStatus[];
  events: DaemonEventRecord[];
};

const RESOLUTIONS: [number, number][] = [
  [854, 480],
  [1280, 720],
  [1920, 1080],
  [2560, 1440],
  [3840, 2160],
];

function resLabel(w: number, h: number): string {
  const names: Record<number, string> = { 480: "480p", 720: "720p", 1080: "1080p", 1440: "1440p", 2160: "4K" };
  return `${names[h] ?? `${h}p`} · ${w}×${h}`;
}

const ANCHOR_LABEL: Record<string, string> = {
  TopLeft: "Top left",
  TopRight: "Top right",
  BottomLeft: "Bottom left",
  BottomRight: "Bottom right",
  TopCenter: "Top center",
  BottomCenter: "Bottom center",
  LeftCenter: "Left center",
  RightCenter: "Right center",
  Free: "Free position",
};

const HOTKEY_ROWS: { action: HotkeyAction; field: keyof DaemonSettings["hotkeys"]; label: string; desc: string }[] = [
  { action: "SaveClip", field: "save_clip", label: "Save clip", desc: "Exports the replay buffer to the clips folder." },
  { action: "DropBookmark", field: "bookmark", label: "Drop bookmark", desc: "Marks the current moment to keep in the ring." },
  { action: "ToggleRecording", field: "toggle_replay", label: "Toggle replay", desc: "Pauses or resumes buffering." },
  { action: "ToggleMic", field: "toggle_mic", label: "Toggle mic", desc: "Mutes or unmutes the microphone track." },
  { action: "QuickPanel", field: "quick_panel", label: "Quick panel", desc: "Opens the in-game quick settings panel." },
];

function hexA(hex: string, a: number): string {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${a})`;
}

function SliderRow({
  label,
  pill,
  description,
  value,
  min,
  max,
  step,
  onCommit,
  children,
  disabled,
}: {
  label: string;
  pill?: PillKind;
  description?: string;
  value: number;
  min: number;
  max: number;
  step: number;
  onCommit: (v: number) => void;
  children?: React.ReactNode;
  disabled?: boolean;
}) {
  return (
    <div className="py-3">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-[13.5px] font-medium">{label}</span>
            {pill && <Pill kind={pill} />}
          </div>
          {description && <p className="mt-1 text-[12px] leading-relaxed text-muted">{description}</p>}
        </div>
        <div className="flex shrink-0 items-center gap-2 text-[13px] tabular-nums">{children}</div>
      </div>
      <div className="mt-3">
        <Slider value={value} min={min} max={max} step={step} onCommit={onCommit} label={label} disabled={disabled} />
      </div>
    </div>
  );
}

export function SettingsView({ link, stats, settings, hotkeyStatus, events }: Props) {
  const [tab, setTab] = useState<TabId>("capture");
  const [toast, setToast] = useState<Toast | null>(null);
  const toastTimer = useRef<number | null>(null);
  const [caps, setCaps] = useState<EncoderCapsDto | null>(null);
  const [picking, setPicking] = useState<FolderKind | null>(null);
  const [pickingPos, setPickingPos] = useState(false);
  const [sessions, setSessions] = useState<AudioSessionInfo[] | null>(null);
  const [sessionsBusy, setSessionsBusy] = useState(false);
  const [devices, setDevices] = useState<OutputDeviceInfo[] | null>(null);
  const [devicesBusy, setDevicesBusy] = useState(false);

  const showToast = useCallback((text: string, kind: Toast["kind"] = "success") => {
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    setToast({ id: Date.now(), text, kind });
    toastTimer.current = window.setTimeout(() => setToast(null), 2800);
  }, []);

  useEffect(
    () => () => {
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
    },
    [],
  );

  const send = useCallback(
    async (cmd: IpcCommand): Promise<boolean> => {
      try {
        await invokeCommand(cmd);
        return true;
      } catch {
        showToast("Daemon offline — change not saved", "warning");
        return false;
      }
    },
    [showToast],
  );

  useEffect(() => {
    void fetchEncoderCaps().then(setCaps);
  }, []);

  // React to daemon events (dialog results, async lists, errors). Drained in
  // order so FolderPicked is never lost when a Snapshot/Stats arrives in the
  // same batch.
  useEventFeed(events, (evt) => {
    if ("Error" in evt) {
      if (evt.Error.code === "folder_failed") setPicking(null);
      showToast(evt.Error.message, "warning");
    } else if ("FolderPicked" in evt) {
      setPicking(null);
      setPicking(null);
      if (evt.FolderPicked.path) {
        showToast(
          evt.FolderPicked.kind === "Clips"
            ? "Clips folder updated"
            : "Temp folder saved — applies on next restart",
        );
      }
    } else if ("ToastPlacementPicked" in evt) {
      setPickingPos(false);
      if (evt.ToastPlacementPicked.confirmed) showToast("Toast position updated");
    } else if ("AudioSessions" in evt) {
      setSessions(evt.AudioSessions);
      setSessionsBusy(false);
    } else if ("OutputDevices" in evt) {
      setDevices(evt.OutputDevices);
      setDevicesBusy(false);
    }
  });

  // Lazy-load audio tab data the first time it opens.
  useEffect(() => {
    if (tab !== "audio") return;
    if (sessions === null && !sessionsBusy) {
      setSessionsBusy(true);
      void send("ListAudioSessions");
    }
    if (devices === null && !devicesBusy) {
      setDevicesBusy(true);
      void send("ListOutputDevices");
    }
  }, [tab, sessions, devices, sessionsBusy, devicesBusy, send]);

  // A picker that never answers (e.g. daemon stopped) must not stay pending.
  useEffect(() => {
    if (!picking) return;
    const t = window.setTimeout(() => setPicking(null), 120_000);
    return () => window.clearTimeout(t);
  }, [picking]);
  useEffect(() => {
    if (!pickingPos) return;
    const t = window.setTimeout(() => setPickingPos(false), 120_000);
    return () => window.clearTimeout(t);
  }, [pickingPos]);

  const hotkeyByAction = useMemo(() => {
    const m = new Map<HotkeyAction, HotkeyStatus>();
    for (const s of hotkeyStatus) m.set(s.action, s);
    return m;
  }, [hotkeyStatus]);

  const connected = link.connected;
  const audioTracks = stats?.audio_tracks ?? [];

  const estimates = useMemo(() => {
    if (!settings) return null;
    const tracks = Math.max(1, audioTracks.length);
    const totalKbps = settings.bitrate_kbps + settings.audio_bitrate_kbps * tracks;
    const ramMb = (totalKbps * settings.replay_duration_secs) / 8 / 1024;
    const tbwPerYear = (totalKbps / 8) * 3600 * 2 * 365 / (1024 * 1024);
    return { ramMb, tbwPerYear, totalKbps };
  }, [settings, audioTracks.length]);

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-12 shrink-0 items-center justify-between gap-6 px-8">
        <div className="flex min-w-0 flex-col justify-center">
          <h1 className="text-[22px] leading-none">Settings</h1>
          <p className="mt-2 truncate text-[12.5px] leading-none text-muted">
            Every change is saved to config.json. Pills show when a setting takes effect.
          </p>
        </div>
        <span
          className={
            "flex items-center gap-2 rounded-full bg-panel px-3 py-1.5 text-[12px] " +
            (connected ? "text-muted" : "text-muted")
          }
        >
          <span className={"h-2 w-2 rounded-full " + (connected ? "bg-success" : "bg-warning")} />
          {connected ? "Daemon connected" : "Daemon offline"}
        </span>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-8 pb-8 pt-7">
        <div role="tablist" aria-label="Settings sections" className="flex flex-wrap gap-1.5">
          {TABS.map((t) => {
            const Icon = t.icon;
            const active = t.id === tab;
            return (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => setTab(t.id)}
                className={
                  "inline-flex h-9 items-center gap-2 rounded-[10px] px-3.5 text-[13px] font-medium transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] " +
                  (active ? "bg-panel text-ink" : "text-muted hover:text-ink")
                }
              >
                <Icon size={15} strokeWidth={1.8} />
                {t.label}
              </button>
            );
          })}
        </div>

        {!settings ? (
          <div className="card mt-5 flex items-start gap-3 p-5">
            <Monitor size={18} strokeWidth={1.8} className="mt-0.5 text-warning" />
            <div>
              <div className="font-display text-[14px] font-semibold">Daemon offline</div>
              <p className="mt-1 text-[13px] leading-relaxed text-muted">
                Settings load as soon as <span className="text-ink">leapa-daemon</span> is running. This
                window reconnects on its own over the local pipe.
              </p>
            </div>
          </div>
        ) : (
          <div className="mt-5 flex flex-col gap-4">
            {tab === "capture" && (
              <>
                <Card title="Replay" description="How much gameplay the instant-replay ring keeps.">
                  <div className="flex flex-col gap-1">
                    <SliderRow
                      label="Replay duration"
                      pill="live"
                      description="Drag the slider or type seconds (10 s – 10 min). The ring adapts immediately."
                      value={settings.replay_duration_secs}
                      min={10}
                      max={600}
                      step={5}
                      onCommit={(v) => void send({ SetReplayDuration: { seconds: v } })}
                    >
                      <NumberField
                        label="Replay duration in seconds"
                        value={settings.replay_duration_secs}
                        min={10}
                        max={600}
                        step={1}
                        suffix="s"
                        onCommit={(v) => void send({ SetReplayDuration: { seconds: v } })}
                      />
                    </SliderRow>
                    <Row
                      label="Desktop Capture"
                      pill="live"
                      description="Capture the desktop whenever no supported game is in the foreground."
                    >
                      <Toggle
                        label="Desktop Capture"
                        checked={settings.desktop_capture}
                        onChange={(v) => void send({ SetDesktopCapture: { enabled: v } })}
                      />
                    </Row>
                    <Row
                      label="Game Capture"
                      pill="live"
                      description="Capture automatically when a fullscreen or borderless game is detected."
                    >
                      <Toggle
                        label="Game Capture"
                        checked={settings.game_capture}
                        onChange={(v) => void send({ SetGameCapture: { enabled: v } })}
                      />
                    </Row>
                  </div>
                </Card>

                <Card title="Video" description="Resolution, frame rate and bitrate shape the buffer size and SSD wear.">
                  <div className="flex flex-col gap-1">
                    <Row label="Monitor" pill="restart" description="Display that is captured.">
                      <Dropdown
                        label="Monitor"
                        value={settings.monitor}
                        options={(settings.monitors ?? [{ index: 0, label: "Display 1" }]).map((m) => ({
                          value: m.index,
                          label: m.label,
                        }))}
                        onChange={(v) => void send({ SetMonitor: { monitor: v } })}
                        minWidth={220}
                      />
                    </Row>
                    <Row label="Resolution" pill="restart" description="Encoder output. Native follows the monitor.">
                      <Dropdown
                        label="Resolution"
                        value={settings.resolution ? `${settings.resolution[0]}x${settings.resolution[1]}` : "0x0"}
                        options={[
                          { value: "0x0", label: "Native monitor" },
                          ...(() => {
                            const base = RESOLUTIONS.map(([w, h]) => ({ value: `${w}x${h}`, label: resLabel(w, h) }));
                            const cur = settings.resolution;
                            if (cur) {
                              const key = `${cur[0]}x${cur[1]}`;
                              if (!base.some((o) => o.value === key)) {
                                base.push({ value: key, label: `${cur[0]}×${cur[1]}` });
                              }
                            }
                            return base;
                          })(),
                        ]}
                        onChange={(v) => {
                          const [w, h] = String(v).split("x").map(Number);
                          void send({ SetResolution: { width: w || 0, height: h || 0 } });
                        }}
                        minWidth={200}
                      />
                    </Row>
                    <Row label="Frame rate" pill="restart" description="Frames captured and encoded per second.">
                      <Segmented
                        value={settings.fps}
                        options={(() => {
                          const opts = [30, 60, 120].map((v) => ({ value: v, label: `${v}` }));
                          if (!opts.some((o) => o.value === settings.fps)) {
                            opts.push({ value: settings.fps, label: `${settings.fps}` });
                            opts.sort((a, b) => a.value - b.value);
                          }
                          return opts;
                        })()}
                        onChange={(v) => void send({ SetFps: { fps: v } })}
                      />
                    </Row>
                    <SliderRow
                      label="Video bitrate"
                      pill="restart"
                      description="Higher bitrate means sharper motion and a larger buffer."
                      value={Math.round(settings.bitrate_kbps / 1000)}
                      min={2}
                      max={80}
                      step={1}
                      onCommit={(v) => void send({ SetBitrate: { kbps: v * 1000 } })}
                    >
                      <span>
                        {Math.round(settings.bitrate_kbps / 1000)}
                        <span className="text-muted"> Mbps</span>
                      </span>
                    </SliderRow>
                    {estimates && (
                      <div className="mb-1 flex flex-wrap items-center gap-2 text-[12px] text-muted">
                        <span className="inline-flex items-center gap-1.5 rounded-full bg-panel px-2.5 py-1">
                          <HardDrive size={12} strokeWidth={1.8} />
                          Buffer ≈ {estimates.ramMb >= 1024 ? `${(estimates.ramMb / 1024).toFixed(1)} GB` : `${Math.round(estimates.ramMb)} MB`} RAM
                        </span>
                        <span className="inline-flex items-center gap-1.5 rounded-full bg-panel px-2.5 py-1">
                          <SlidersHorizontal size={12} strokeWidth={1.8} />
                          ≈ {estimates.tbwPerYear.toFixed(1)} TBW / yr at 2 h a day
                        </span>
                        <span className="text-[11.5px]">
                          Estimates include {settings.audio_bitrate_kbps} kbps per audio track.
                        </span>
                      </div>
                    )}
                    <Row
                      label="Codec"
                      pill="restart"
                      description="Hardware video encoder. Availability comes from this GPU's Media Foundation encoders."
                    >
                      <Dropdown<string>
                        label="Codec"
                        value={settings.codec}
                        options={[
                          {
                            value: "H264",
                            label: "H.264",
                            hint: caps ? (caps.h264 ? "Hardware H.264" : "Software fallback") : "Checking GPU…",
                          },
                          {
                            value: "Hevc",
                            label: "HEVC (H.265)",
                            hint: caps ? (caps.hevc ? "Hardware HEVC · hvc1 output" : "GPU has no HEVC encoder") : "Checking GPU…",
                            disabled: !caps?.hevc,
                          },
                          {
                            value: "Av1",
                            label: "AV1",
                            hint: caps
                              ? caps.av1
                                ? "Falls back to H.264 — MF rejects AV1 input"
                                : "GPU has no AV1 encoder"
                              : "Checking GPU…",
                            disabled: !caps?.av1,
                          },
                        ]}
                        onChange={(v) => void send({ SetCodec: { codec: v as VideoCodec } })}
                        minWidth={196}
                      />
                    </Row>
                    {settings.codec === "Av1" && (
                      <p className="mb-1 flex items-start gap-2 text-[12px] leading-relaxed text-muted">
                        <CircleAlert size={13} strokeWidth={1.8} className="mt-0.5 shrink-0 text-warning" />
                        The Media Foundation Sink Writer rejects AV1 NV12 input on this pipeline, so Leapa
                        starts with H.264 instead and reports the fallback in Live.
                      </p>
                    )}
                    {settings.codec === "Hevc" && (
                      <p className="mb-1 flex items-start gap-2 text-[12px] leading-relaxed text-muted">
                        <Info size={13} strokeWidth={1.8} className="mt-0.5 shrink-0" />
                        HEVC is written as hvc1/hvcC. Playback support varies by editor and player.
                      </p>
                    )}
                    <Row label="Capture cursor" pill="live" description="Composite the pointer into recorded frames.">
                      <Toggle
                        label="Capture cursor"
                        checked={settings.capture_cursor}
                        onChange={(v) => void send({ SetCaptureCursor: { enabled: v } })}
                      />
                    </Row>
                  </div>
                </Card>
              </>
            )}

            {tab === "storage" && (
              <>
                <Card title="Buffer" description="Where the replay ring keeps recent segments.">
                  <div className="flex flex-col gap-1">
                    <Row
                      label="Buffer mode"
                      pill="segment"
                      description="RAM is fastest; Disk spares memory; Hybrid keeps the tail in RAM."
                    >
                      <Segmented<BufferMode>
                        value={settings.buffer_mode}
                        options={[
                          { value: "Ram", label: "RAM" },
                          { value: "Disk", label: "Disk" },
                          { value: "Hybrid", label: "Hybrid" },
                        ]}
                        onChange={(v) => void send({ SetBufferMode: { mode: v } })}
                      />
                    </Row>
                    <SliderRow
                      label="RAM cap"
                      pill="restart"
                      description="Memory ceiling for Hybrid mode and the disk spill buffer."
                      value={settings.ram_cap_mb}
                      min={64}
                      max={4096}
                      step={64}
                      onCommit={(v) => void send({ SetRamCap: { mb: v } })}
                    >
                      <span>
                        {settings.ram_cap_mb}
                        <span className="text-muted"> MB</span>
                      </span>
                    </SliderRow>
                  </div>
                </Card>

                <Card title="Folders" description="Saved clips and scratch segments live here.">
                  <div className="flex flex-col gap-1">
                    <Row
                      label="Clips folder"
                      pill="live"
                      description="New saves and the quota cleaner use this folder right away."
                    >
                      <span
                        className="max-w-[260px] truncate rounded-[10px] bg-panel px-3 py-2 text-[12px] text-muted"
                        title={settings.clips_dir}
                      >
                        {settings.clips_dir}
                      </span>
                      <button
                        type="button"
                        className="btn btn-ghost h-9 px-3"
                        disabled={!connected || picking !== null}
                        onClick={() => {
                          setPicking("Clips");
                          void send({ PickFolder: { kind: "Clips" } });
                        }}
                      >
                        {picking === "Clips" ? (
                          <Loader2 size={15} strokeWidth={1.8} className="spinner" />
                        ) : (
                          <Folder size={15} strokeWidth={1.8} />
                        )}
                        Choose…
                      </button>
                    </Row>
                    <Row
                      label="Temp buffer folder"
                      pill="restart"
                      description="Scratch space for Disk and Hybrid segments. Switches on the next start."
                    >
                      <span
                        className="max-w-[260px] truncate rounded-[10px] bg-panel px-3 py-2 text-[12px] text-muted"
                        title={settings.temp_dir}
                      >
                        {settings.temp_dir}
                      </span>
                      <button
                        type="button"
                        className="btn btn-ghost h-9 px-3"
                        disabled={!connected || picking !== null}
                        onClick={() => {
                          setPicking("Temp");
                          void send({ PickFolder: { kind: "Temp" } });
                        }}
                      >
                        {picking === "Temp" ? (
                          <Loader2 size={15} strokeWidth={1.8} className="spinner" />
                        ) : (
                          <Folder size={15} strokeWidth={1.8} />
                        )}
                        Choose…
                      </button>
                    </Row>
                  </div>
                </Card>

                <Card title="Storage" description="The quota cleaner removes the oldest unpinned clips first.">
                  <SliderRow
                    label="Hard disk quota"
                    pill="live"
                    description="Checked immediately; bookmarked clips are never deleted."
                    value={Math.max(0, Math.min(500, settings.quota_gb))}
                    min={0}
                    max={500}
                    step={1}
                    onCommit={(v) => void send({ SetQuotaGb: { gb: v } })}
                  >
                    <span>
                      {settings.quota_gb >= 10 ? settings.quota_gb.toFixed(0) : settings.quota_gb.toFixed(2)}
                      <span className="text-muted"> GB</span>
                    </span>
                  </SliderRow>
                  <p className="pb-1 text-[12px] text-muted">
                    Currently using {(Number(stats?.clips_bytes ?? 0) / 1e9).toFixed(2)} GB for {stats?.clips_count ?? 0} clip
                    {(stats?.clips_count ?? 0) === 1 ? "" : "s"}.
                  </p>
                </Card>
              </>
            )}

            {tab === "audio" && (
              <>
                <Card title="Microphone" description="Your mic is always its own AAC track.">
                  <div className="flex flex-col gap-1">
                    <Row label="Microphone" pill="live" description="Mute or unmute any time with the Toggle mic hotkey.">
                      <Toggle
                        label="Microphone"
                        checked={settings.mic_on}
                        onChange={(v) => void send({ SetMicMuted: { muted: !v } })}
                      />
                    </Row>
                    <SliderRow
                      label="Mic gain"
                      pill="live"
                      description="Applied per audio block; 100% is unity gain."
                      value={Math.round(settings.mic_gain_pct)}
                      min={0}
                      max={200}
                      step={5}
                      onCommit={(v) => void send({ SetMicGain: { pct: v } })}
                    >
                      <span>
                        {Math.round(settings.mic_gain_pct)}
                        <span className="text-muted"> %</span>
                      </span>
                    </SliderRow>
                  </div>
                </Card>

                <Card title="Output" description="Preferred playback device for system-level capture.">
                  <Row
                    label="Output device"
                    pill="restart"
                    description="Per-app capture still follows each app's own output device; this preference is used after a restart."
                  >
                    <Dropdown<string>
                      label="Output device"
                      value={settings.output_device_id}
                      options={[
                        { value: "", label: "System default" },
                        ...(devices ?? []).map((d) => ({
                          value: d.id,
                          label: d.name,
                          hint: d.is_default ? "Windows default" : undefined,
                        })),
                      ]}
                      onChange={(v) => void send({ SetOutputDevice: { id: v } })}
                      minWidth={220}
                    />
                  </Row>
                  {devicesBusy && (
                    <p className="pb-1 flex items-center gap-2 text-[12px] text-muted">
                      <Loader2 size={13} strokeWidth={1.8} className="spinner" /> Listing output devices…
                    </p>
                  )}
                </Card>

                <Card title="Encoding" description="AAC-LC stereo 48 kHz per track.">
                  <Row
                    label="Audio bitrate"
                    pill="segment"
                    description="Media Foundation AAC-LC stereo accepts exactly these four rates."
                  >
                    <Segmented<number>
                      value={settings.audio_bitrate_kbps}
                      options={AAC_BITRATES.map((v) => ({ value: v, label: `${v}` }))}
                      onChange={(v) => void send({ SetAudioBitrate: { kbps: v } })}
                    />
                  </Row>
                  <p className="pb-1 text-[12px] text-muted">kbps per track · snapped strictly to 96 / 128 / 160 / 192.</p>
                </Card>

                <Card title="Sources" description="Each app playing audio becomes its own mixer track.">
                  <Row
                    label="Everything Else"
                    pill="restart"
                    description="On: every app with an audio session is captured (plus the mic). Off: microphone only."
                  >
                    <Toggle
                      label="Capture other apps"
                      checked={settings.include_other_apps}
                      onChange={(v) => void send({ SetIncludeOtherApps: { enabled: v } })}
                    />
                  </Row>
                  <div className="flex items-center justify-between py-2">
                    <span className="text-[12.5px] text-muted">Active audio sessions</span>
                    <button
                      type="button"
                      className="btn btn-ghost h-8 px-2.5 text-[12px]"
                      disabled={!connected || sessionsBusy}
                      onClick={() => {
                        setSessionsBusy(true);
                        void send("ListAudioSessions");
                      }}
                    >
                      <RefreshCw size={13} strokeWidth={1.8} className={sessionsBusy ? "spinner" : ""} />
                      Refresh
                    </button>
                  </div>
                  {sessions === null || sessions.length === 0 ? (
                    <p className="pb-2 text-[12.5px] text-muted">
                      {sessions === null ? "Reading sessions…" : "No other app is playing audio right now."}
                    </p>
                  ) : (
                    <ul className="flex flex-col gap-1.5 pb-1">
                      {sessions.map((s) => {
                        const capturing =
                          settings.include_other_apps &&
                          audioTracks.some((t) => t.includes(`pid ${s.root_pid}`));
                        return (
                          <li
                            key={`${s.pid}-${s.name}`}
                            className="flex items-center justify-between gap-3 rounded-[10px] bg-panel px-3 py-2"
                          >
                            <span className="min-w-0">
                              <span className="block truncate text-[13px]">{s.process_name || "Unknown app"}</span>
                              <span className="block truncate text-[11.5px] text-muted">
                                {s.is_system_sounds ? "System sounds" : s.name || "Audio session"} · pid {s.pid}
                              </span>
                            </span>
                            {capturing && (
                              <span className="shrink-0 rounded-full bg-accent-soft px-2 py-0.5 text-[11px] text-ink">
                                Capturing
                              </span>
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </Card>

                <Card title="Feedback">
                  <Row
                    label="Confirmation chime"
                    pill="live"
                    description="Soft chime on clip save — helpful in Exclusive Fullscreen where toasts are hidden."
                  >
                    <Toggle
                      label="Confirmation chime"
                      checked={settings.chime_on_save}
                      onChange={(v) => void send({ SetChimeOnSave: { enabled: v } })}
                    />
                  </Row>
                </Card>
              </>
            )}

            {tab === "hotkeys" && (
              <>
                <Card
                  title="Global hotkeys"
                  description="Click a shortcut, then press the new combination. Conflicts are checked live when the daemon registers it."
                >
                  <div className="flex flex-col gap-1">
                    {HOTKEY_ROWS.map((row) => {
                      const st = hotkeyByAction.get(row.action);
                      return (
                        <div key={row.action} className="py-3">
                          <div className="flex items-center justify-between gap-6">
                            <div className="min-w-0">
                              <div className="flex flex-wrap items-center gap-2">
                                <span className="text-[13.5px] font-medium">{row.label}</span>
                                <Pill kind="live" />
                              </div>
                              <p className="mt-1 text-[12px] leading-relaxed text-muted">{row.desc}</p>
                            </div>
                            <HotkeyButton
                              combo={settings.hotkeys[row.field]}
                              action={row.label}
                              onCapture={(combo) => void send({ SetHotkey: { action: row.action, combo } })}
                            />
                          </div>
                          {st && !st.ok && (
                            <p className="mt-2 flex items-center gap-1.5 text-[12px] text-warning">
                              <CircleAlert size={13} strokeWidth={1.8} />
                              {row.label}: {st.detail}
                            </p>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </Card>

                <Card title="Overlay & toasts" description="Toasts are drawn by Leapa's own layered Direct2D window — no injection.">
                  <Row
                    label="Toast position"
                    pill="live"
                    description={`Currently ${ANCHOR_LABEL[settings.toast_placement.anchor] ?? settings.toast_placement.anchor} · Display ${
                      settings.toast_placement.monitor + 1
                    }${
                      settings.toast_placement.anchor === "Free"
                        ? ` (${settings.toast_placement.x}, ${settings.toast_placement.y})`
                        : ""
                    }. Drag the preview where notifications should appear; release to confirm, Esc to cancel.`}
                  >
                    <button
                      type="button"
                      className="btn btn-primary h-9 px-3.5"
                      disabled={!connected || pickingPos}
                      onClick={() => {
                        setPickingPos(true);
                        void send("PickToastPosition");
                      }}
                    >
                      {pickingPos ? (
                        <Loader2 size={15} strokeWidth={1.8} className="spinner" />
                      ) : (
                        <Monitor size={15} strokeWidth={1.8} />
                      )}
                      Adjust toast position
                    </button>
                  </Row>
                  <div className="flex flex-col gap-2 pb-1 pt-2 text-[12px] leading-relaxed text-muted">
                    <p className="flex items-start gap-2">
                      <Info size={13} strokeWidth={1.8} className="mt-0.5 shrink-0" />
                      <span>
                        Works in Borderless Windowed and in almost every "Fullscreen" game: Windows Fullscreen
                        Optimizations (FSO) presents those games as flip-model borderless windows, so Leapa's safe
                        layered overlay appears on top with zero injection or hooks.
                      </span>
                    </p>
                    <p className="flex items-start gap-2">
                      <CircleAlert size={13} strokeWidth={1.8} className="mt-0.5 shrink-0" />
                      <span>
                        Only legacy Exclusive Fullscreen (or a game with FSO manually disabled) hides the visual
                        toast. Recording, hotkeys, the Tray and the confirmation chime keep working there.
                      </span>
                    </p>
                  </div>
                </Card>

                <Card
                  title="Startup"
                  description="Runs the headless tray helper at sign-in so Leapa is always ready."
                >
                  <Row
                    label="Start minimized with Windows"
                    pill="live"
                    description="Writes or removes the per-user HKCU Run entry named Leapa that starts leapa-daemon minimized in the tray. No administrator rights needed."
                  >
                    <Toggle
                      label="Start minimized with Windows"
                      checked={settings.start_with_windows}
                      onChange={(v) => void send({ SetStartWithWindows: { enabled: v } })}
                    />
                  </Row>
                </Card>

                <Card title="Anti-cheat transparency">
                  <div className="grid grid-cols-1 gap-4 pt-1 xl:grid-cols-2">
                    <div>
                      <div className="flex items-center gap-2 text-[12.5px] font-medium">
                        <ShieldCheck size={15} strokeWidth={1.8} className="text-success" />
                        Safe OS APIs Leapa uses
                      </div>
                      <ul className="mt-2 flex flex-col gap-1.5 text-[12.5px] text-muted">
                        {[
                          "DXGI Desktop Duplication and Windows Graphics Capture",
                          "WASAPI render-device and process loopback for audio",
                          "RegisterHotKey for global shortcuts",
                          "Layered Win32 overlay windows drawn with Direct2D",
                          "SHQueryUserNotificationState for game detection",
                        ].map((t) => (
                          <li key={t} className="flex items-start gap-2">
                            <Check size={13} strokeWidth={2} className="mt-0.5 shrink-0 text-success" />
                            {t}
                          </li>
                        ))}
                      </ul>
                    </div>
                    <div>
                      <div className="flex items-center gap-2 text-[12.5px] font-medium">
                        <Ban size={15} strokeWidth={1.8} className="text-danger" />
                        What Leapa never touches
                      </div>
                      <ul className="mt-2 flex flex-col gap-1.5 text-[12.5px] text-muted">
                        {[
                          "No DLL injection or CreateRemoteThread",
                          "No DirectX / Vulkan Present or SwapChain hooks",
                          "No kernel drivers or filter drivers",
                          "No ReadProcessMemory / WriteProcessMemory on games",
                          "No SendInput or low-level keyboard / mouse hooks",
                        ].map((t) => (
                          <li key={t} className="flex items-start gap-2">
                            <X size={13} strokeWidth={2} className="mt-0.5 shrink-0 text-danger" />
                            {t}
                          </li>
                        ))}
                      </ul>
                    </div>
                  </div>
                  <p className="pt-3 text-[12px] text-muted">
                    No game process is ever opened or modified. Details: docs/ANTI_CHEAT_POLICY.md.
                  </p>
                </Card>
              </>
            )}

            {tab === "themes" && (
              <>
                <Card
                  title="Themes"
                  description="Switch instantly with data-theme; the choice is saved to config.json."
                >
                  <div className="grid grid-cols-1 gap-3 pt-2 md:grid-cols-2">
                    {THEMES.map((t) => {
                      const [canvas, accent, ink] = t.swatch;
                      const selected = settings.theme_id === t.id;
                      return (
                        <button
                          key={t.id}
                          type="button"
                          role="radio"
                          aria-checked={selected}
                          onClick={() => {
                            applyTheme(t.id as ThemeId);
                            void send({ SetTheme: { theme_id: t.id } });
                          }}
                          className={
                            "rounded-[14px] bg-panel p-3 text-left transition-[transform,background-color] duration-150 ease-out active:scale-[0.97] " +
                            (selected ? "ring-2 ring-[color:var(--c-accent)]" : "hover:bg-line")
                          }
                        >
                          <div
                            className="relative h-[104px] overflow-hidden rounded-[10px]"
                            style={{ background: canvas }}
                            aria-hidden="true"
                          >
                            <div
                              className="absolute inset-y-0 left-0 flex w-[34%] flex-col gap-2 p-2.5"
                              style={{ background: hexA(ink, 0.06) }}
                            >
                              <span className="h-2.5 w-2.5 rounded-[4px]" style={{ background: accent }} />
                              <span className="h-1.5 w-4/5 rounded-full" style={{ background: hexA(ink, 0.28) }} />
                              <span className="h-1.5 w-3/5 rounded-full" style={{ background: hexA(ink, 0.18) }} />
                              <span className="h-1.5 w-2/3 rounded-full" style={{ background: hexA(ink, 0.18) }} />
                            </div>
                            <div className="absolute inset-y-0 left-[34%] right-0 flex flex-col gap-2 p-3">
                              <span className="h-2 w-1/2 rounded-full" style={{ background: hexA(ink, 0.6) }} />
                              <span className="h-1.5 w-3/4 rounded-full" style={{ background: hexA(ink, 0.22) }} />
                              <div className="mt-auto flex items-center gap-1.5">
                                <span className="h-5 w-14 rounded-full" style={{ background: accent }} />
                                <span className="h-5 w-10 rounded-full" style={{ background: hexA(ink, 0.12) }} />
                              </div>
                            </div>
                          </div>
                          <div className="mt-3 flex items-center justify-between gap-2 px-0.5">
                            <span className="flex items-center gap-2">
                              <span
                                className="h-2 w-2 rounded-full"
                                style={{ background: accent }}
                                aria-hidden="true"
                              />
                              <span className="font-display text-[13.5px] font-semibold">{t.name}</span>
                            </span>
                            {selected && <Check size={15} strokeWidth={2} className="text-accent" />}
                          </div>
                        </button>
                      );
                    })}
                  </div>
                  <p className="flex items-start gap-2 pt-3 text-[12px] leading-relaxed text-muted">
                    <Palette size={13} strokeWidth={1.8} className="mt-0.5 shrink-0" />
                    Sora 600 for headings, Inter for body text, tabular figures for every number. Themes also set the
                    native HUD accents after the next daemon start.
                  </p>
                </Card>
              </>
            )}
          </div>
        )}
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
