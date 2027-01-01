import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Bookmark,
  Check,
  Copy,
  Film,
  FolderOpen,
  Loader2,
  Mic,
  Pin,
  PinOff,
  RefreshCw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import {
  clipThumbnail,
  copyClipToClipboard,
  formatMB,
  invokeCommand,
  type ClipSummary,
  type IpcEvent,
} from "../ipc";
import type { DaemonLink } from "../lib/useDaemon";
import { Segmented } from "../components/Controls";

type Filter = "all" | "pinned" | "bookmarked";
type Toast = { id: number; text: string; kind: "success" | "warning" };

type Props = {
  link: DaemonLink;
  clips: ClipSummary[];
  lastEvent: { evt: IpcEvent; seq: number } | null;
  onOpenEditor: (clip: ClipSummary) => void;
};

const thumbCache = new Map<string, string | null>();

function useThumb(path: string): string | null | undefined {
  const [thumb, setThumb] = useState<string | null | undefined>(() => thumbCache.get(path));
  useEffect(() => {
    if (thumbCache.has(path)) {
      setThumb(thumbCache.get(path));
      return;
    }
    let alive = true;
    const hasTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
    if (!hasTauri) {
      thumbCache.set(path, null);
      setThumb(null);
      return;
    }
    clipThumbnail(path, 320)
      .then((url) => {
        thumbCache.set(path, url);
        if (alive) setThumb(url);
      })
      .catch(() => {
        thumbCache.set(path, null);
        if (alive) setThumb(null);
      });
    return () => {
      alive = false;
    };
  }, [path]);
  return thumb;
}

function clipDate(ms: number): string {
  if (!ms) return "—";
  try {
    return new Date(ms).toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return "—";
  }
}

function ClipCard({
  clip,
  connected,
  confirming,
  busy,
  onAskDelete,
  onCancelDelete,
  onDelete,
  onPin,
  onCopy,
  onFolder,
  onOpen,
}: {
  clip: ClipSummary;
  connected: boolean;
  confirming: boolean;
  busy: string | null;
  onAskDelete: () => void;
  onCancelDelete: () => void;
  onDelete: () => void;
  onPin: () => void;
  onCopy: () => void;
  onFolder: () => void;
  onOpen: () => void;
}) {
  const thumb = useThumb(clip.path);
  const deleting = busy === `del:${clip.id}`;
  const pinning = busy === `pin:${clip.id}`;
  const copying = busy === `copy:${clip.id}`;

  return (
    <article className="flex flex-col rounded-[14px] bg-surface p-3">
      <button
        type="button"
        onClick={onOpen}
        className="group relative block aspect-video w-full overflow-hidden rounded-[10px] bg-panel text-left transition-transform duration-150 ease-out active:scale-[0.99]"
        aria-label={`Open ${clip.id} in the editor`}
      >
        {typeof thumb === "string" ? (
          <img src={thumb} alt="" className="h-full w-full object-cover" draggable={false} />
        ) : (
          <span className="grid h-full w-full place-items-center text-muted">
            {thumb === undefined ? <Loader2 size={20} className="spinner" /> : <Film size={22} strokeWidth={1.8} />}
          </span>
        )}
        <span className="pointer-events-none absolute right-2 bottom-2 rounded-[6px] bg-black/70 px-1.5 py-0.5 text-[11px] tabular-nums text-white">
          {clip.duration_us > 0 ? `${(clip.duration_us / 1e6).toFixed(1)} s` : "—"}
        </span>
        <span className="pointer-events-none absolute bottom-2 left-2 flex items-center gap-1 rounded-[6px] bg-black/70 px-1.5 py-0.5 text-[11px] tabular-nums text-white">
          <Mic size={11} strokeWidth={2} />
          {clip.audio_tracks}
        </span>
        {(clip.pinned || clip.bookmarked) && (
          <span className="pointer-events-none absolute top-2 left-2 flex items-center gap-1">
            {clip.pinned && (
              <span className="grid h-6 w-6 place-items-center rounded-[6px] bg-black/70 text-[color:var(--c-accent)]">
                <Pin size={13} strokeWidth={2} />
              </span>
            )}
            {clip.bookmarked && (
              <span className="grid h-6 w-6 place-items-center rounded-[6px] bg-black/70 text-white">
                <Bookmark size={13} strokeWidth={2} />
              </span>
            )}
          </span>
        )}
      </button>

      <div className="mt-3 min-w-0 px-1">
        <div className="truncate text-[13.5px] font-medium" title={clip.id}>
          {clip.id}
        </div>
        <div className="mt-1 flex flex-wrap items-center gap-x-2 text-[12px] text-muted">
          <span className="tabular-nums">{formatMB(clip.size_bytes)}</span>
          <span aria-hidden="true">·</span>
          <span className="tabular-nums">{clipDate(clip.created_unix_ms)}</span>
          {clip.width > 0 && (
            <>
              <span aria-hidden="true">·</span>
              <span className="tabular-nums">
                {clip.width}×{clip.height}
              </span>
            </>
          )}
        </div>
      </div>

      {confirming ? (
        <div className="mt-3 flex items-center justify-between gap-2 rounded-[10px] bg-panel px-3 py-2">
          <span className="min-w-0 text-[12.5px]">Delete this clip?</span>
          <span className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              className="btn btn-danger h-8 px-3 text-[12px]"
              disabled={deleting}
              onClick={onDelete}
            >
              {deleting && <Loader2 size={13} className="spinner" />}
              Delete
            </button>
            <button
              type="button"
              className="btn btn-ghost h-8 px-3 text-[12px]"
              disabled={deleting}
              onClick={onCancelDelete}
            >
              Cancel
            </button>
          </span>
        </div>
      ) : (
        <div className="mt-3 flex items-center gap-1.5">
          <button
            type="button"
            className="btn btn-primary h-9 flex-1 px-3 text-[12.5px]"
            onClick={onOpen}
            disabled={!connected}
          >
            Open in Editor
          </button>
          <button
            type="button"
            className="btn btn-ghost h-9 w-9 px-0"
            title={clip.pinned ? "Unpin" : "Pin — protects from the quota cleaner"}
            aria-label={clip.pinned ? "Unpin clip" : "Pin clip"}
            disabled={!connected || pinning}
            onClick={onPin}
          >
            {pinning ? (
              <Loader2 size={15} className="spinner" />
            ) : clip.pinned ? (
              <PinOff size={15} strokeWidth={1.8} className="text-[color:var(--c-accent)]" />
            ) : (
              <Pin size={15} strokeWidth={1.8} />
            )}
          </button>
          <button
            type="button"
            className="btn btn-ghost h-9 w-9 px-0"
            title="Show in Explorer"
            aria-label="Show clip in Explorer"
            disabled={!connected}
            onClick={onFolder}
          >
            <FolderOpen size={15} strokeWidth={1.8} />
          </button>
          <button
            type="button"
            className="btn btn-ghost h-9 w-9 px-0"
            title="Copy to clipboard (file) — paste into Discord"
            aria-label="Copy clip to clipboard"
            disabled={!connected || copying}
            onClick={onCopy}
          >
            {copying ? <Loader2 size={15} className="spinner" /> : <Copy size={15} strokeWidth={1.8} />}
          </button>
          <button
            type="button"
            className="btn btn-ghost h-9 w-9 px-0"
            title="Delete clip"
            aria-label="Delete clip"
            disabled={!connected || deleting}
            onClick={onAskDelete}
          >
            <Trash2 size={15} strokeWidth={1.8} />
          </button>
        </div>
      )}
    </article>
  );
}

export function LibraryView({ link, clips, lastEvent, onOpenEditor }: Props) {
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [toast, setToast] = useState<Toast | null>(null);
  const toastTimer = useRef<number | null>(null);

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

  useEffect(() => {
    const evt = lastEvent?.evt;
    if (!evt) return;
    if ("ClipDeleted" in evt) {
      setBusy(null);
      setConfirmDelete(null);
      showToast("Clip deleted");
    } else if ("Error" in evt) {
      setBusy(null);
      showToast(evt.Error.message, "warning");
    }
  }, [lastEvent, showToast]);

  const counts = useMemo(
    () => ({
      all: clips.length,
      pinned: clips.filter((c) => c.pinned).length,
      bookmarked: clips.filter((c) => c.bookmarked).length,
      bytes: clips.reduce((a, c) => a + c.size_bytes, 0),
    }),
    [clips],
  );

  const shown = useMemo(() => {
    const q = search.trim().toLowerCase();
    return clips.filter((c) => {
      if (filter === "pinned" && !c.pinned) return false;
      if (filter === "bookmarked" && !c.bookmarked) return false;
      if (q && !c.id.toLowerCase().includes(q) && !c.path.toLowerCase().includes(q)) return false;
      return true;
    });
  }, [clips, filter, search]);

  async function run(id: string, cmd: Parameters<typeof invokeCommand>[0], label: string) {
    setBusy(id);
    try {
      await invokeCommand(cmd);
      if (label) showToast(label);
    } catch {
      showToast("Daemon offline — change not saved", "warning");
    } finally {
      setBusy((b) => (b === id ? null : b));
    }
  }

  async function onCopy(clip: ClipSummary) {
    const key = `copy:${clip.id}`;
    setBusy(key);
    try {
      await copyClipToClipboard(clip.path);
      showToast("Copied to clipboard — paste into Discord or Explorer");
    } catch {
      showToast("Clipboard copy failed", "warning");
    } finally {
      setBusy((b) => (b === key ? null : b));
    }
  }

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-12 shrink-0 items-center justify-between gap-6 px-8">
        <div className="flex min-w-0 flex-col justify-center">
          <h1 className="text-[22px] leading-none">Library</h1>
          <p className="mt-2 truncate text-[12.5px] leading-none text-muted tabular-nums">
            {counts.all} clip{counts.all === 1 ? "" : "s"} · {formatMB(counts.bytes)}
          </p>
        </div>
        <button
          type="button"
          className="btn btn-ghost h-9 px-3"
          disabled={!link.connected}
          onClick={() => void invokeCommand("ListClips").catch(() => showToast("Daemon offline", "warning"))}
          title="Rescan the clips folder"
        >
          <RefreshCw size={15} strokeWidth={1.8} />
          Refresh
        </button>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-8 pb-8 pt-7">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <label className="relative block w-full max-w-[280px]">
            <Search
              size={15}
              strokeWidth={1.8}
              className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted"
            />
            <input
              type="search"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Search clips"
              aria-label="Search clips"
              className="field h-9 w-full rounded-[10px] bg-panel pr-3 pl-9 text-[13px] placeholder:text-muted"
            />
          </label>
          <Segmented<Filter>
            value={filter}
            options={[
              { value: "all", label: `All (${counts.all})` },
              { value: "pinned", label: `Pinned (${counts.pinned})` },
              { value: "bookmarked", label: `Bookmarked (${counts.bookmarked})` },
            ]}
            onChange={setFilter}
          />
        </div>

        {clips.length === 0 ? (
          <div className="card mt-5 flex items-start gap-3 p-5">
            <Film size={18} strokeWidth={1.8} className="mt-0.5 text-muted" />
            <div>
              <div className="font-display text-[14px] font-semibold">No clips yet</div>
              <p className="mt-1 text-[13px] leading-relaxed text-muted">
                Press <span className="text-ink">Save clip</span> in Live (or Ctrl+Alt+S in game) and the clip
                shows up here with a preview frame.
              </p>
            </div>
          </div>
        ) : shown.length === 0 ? (
          <div className="card mt-5 p-5 text-[13px] text-muted">No clips match this search or filter.</div>
        ) : (
          <div className="mt-5 grid gap-4 [grid-template-columns:repeat(auto-fill,minmax(264px,1fr))]">
            {shown.map((clip) => (
              <ClipCard
                key={clip.id}
                clip={clip}
                connected={link.connected}
                confirming={confirmDelete === clip.id}
                busy={busy}
                onAskDelete={() => setConfirmDelete(clip.id)}
                onCancelDelete={() => setConfirmDelete(null)}
                onDelete={() => {
                  setBusy(`del:${clip.id}`);
                  void invokeCommand({ DeleteClip: { clip_id: clip.id } }).catch(() => {
                    setBusy(null);
                    showToast("Daemon offline — clip not deleted", "warning");
                  });
                }}
                onPin={() =>
                  void run(
                    `pin:${clip.id}`,
                    { PinClip: { clip_id: clip.id, pinned: !clip.pinned } },
                    clip.pinned ? "Unpinned" : "Pinned — protected from cleanup",
                  )
                }
                onCopy={() => void onCopy(clip)}
                onFolder={() =>
                  void invokeCommand({ OpenClipFolder: { clip_id: clip.id } }).catch(() =>
                    showToast("Daemon offline", "warning"),
                  )
                }
                onOpen={() => onOpenEditor(clip)}
              />
            ))}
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
