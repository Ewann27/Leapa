import { useEffect, useState } from "react";
import { Clapperboard, Film, House, Scissors, Settings } from "lucide-react";
import { BrandTile } from "./components/BrandMark";
import { useDaemon } from "./lib/useDaemon";
import { applyTheme, type ThemeId } from "./lib/theme";
import type { ClipSummary } from "./ipc";
import { HomeView } from "./views/HomeView";
import { SettingsView } from "./views/SettingsView";
import { LibraryView } from "./views/LibraryView";
import { EditorView } from "./views/EditorView";

type ViewId = "home" | "settings" | "library" | "editor";

const NAV: { id: ViewId; label: string; icon: typeof House }[] = [
  { id: "home", label: "Home", icon: House },
  { id: "settings", label: "Settings", icon: Settings },
  { id: "library", label: "Library", icon: Film },
  { id: "editor", label: "Editor", icon: Scissors },
];

export default function App() {
  const { link, stats, clips, settings, hotkeyStatus, lastEvent } = useDaemon();
  const [view, setView] = useState<ViewId>("home");
  const [editorClipId, setEditorClipId] = useState<string | null>(null);

  // The daemon persists the theme id in config.json; follow it on attach/change.
  useEffect(() => {
    if (settings?.theme_id) applyTheme(settings.theme_id as ThemeId);
  }, [settings?.theme_id]);

  // Keep the editor clip fresh (pin/bookmark/size) when the list updates.
  const editorClip: ClipSummary | null = editorClipId
    ? (clips.find((c) => c.id === editorClipId) ?? null)
    : null;
  const effectiveView: ViewId = view === "editor" && !editorClip ? "library" : view;

  return (
    <div className="flex h-full w-full overflow-hidden bg-canvas text-ink">
      <aside className="flex w-[240px] shrink-0 flex-col bg-surface px-4 py-5">
        <div className="flex items-center gap-2.5 px-2">
          <BrandTile size={32} />
          <span className="font-display text-[19px] font-semibold tracking-[-0.03em]">Leapa</span>
        </div>

        <nav className="mt-8 flex flex-col gap-1" aria-label="Main">
          {NAV.map((item) => {
            const Icon = item.icon;
            const needsClip = item.id === "editor";
            const disabled = needsClip && !editorClip;
            const active = effectiveView === item.id;
            return (
              <button
                key={item.id}
                type="button"
                aria-current={active ? "page" : undefined}
                disabled={disabled}
                title={disabled ? "Open a clip from Library first" : undefined}
                onClick={() => setView(item.id)}
                className={
                  "flex h-10 items-center gap-2.5 rounded-[10px] px-3 text-[13.5px] font-medium transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] disabled:opacity-45 " +
                  (active ? "bg-panel text-ink" : "text-muted hover:text-ink disabled:hover:text-muted")
                }
              >
                <Icon size={17} strokeWidth={1.8} />
                {item.label}
              </button>
            );
          })}
        </nav>

        <div className="flex-1" />

        <div className="flex items-start gap-2.5 rounded-[10px] px-2 py-2">
          <span
            className={
              "mt-1 h-2.5 w-2.5 shrink-0 rounded-full " +
              (link.connected ? "bg-success" : "bg-warning")
            }
            aria-hidden="true"
          />
          <div className="min-w-0">
            <div className="text-[12.5px] font-medium">
              {link.connected ? "Daemon connected" : "Daemon offline"}
            </div>
            <div className="mt-0.5 truncate text-[11.5px] text-muted" title={link.lastError ?? undefined}>
              {link.connected ? "\\\\.\\pipe\\leapa-daemon" : "Start leapa-daemon"}
            </div>
          </div>
        </div>

        <div className="mt-3 flex items-center gap-2 px-2 text-[11px] text-muted">
          <Clapperboard size={12} strokeWidth={1.8} />
          Instant replay for Windows
        </div>
      </aside>

      <main className="flex min-w-0 flex-1 flex-col pt-7">
        {effectiveView === "home" && (
          <HomeView link={link} stats={stats} clips={clips} lastEvent={lastEvent} />
        )}
        {effectiveView === "settings" && (
          <SettingsView
            link={link}
            stats={stats}
            settings={settings}
            hotkeyStatus={hotkeyStatus}
            lastEvent={lastEvent}
          />
        )}
        {effectiveView === "library" && (
          <LibraryView
            link={link}
            clips={clips}
            lastEvent={lastEvent}
            onOpenEditor={(clip) => {
              setEditorClipId(clip.id);
              setView("editor");
            }}
          />
        )}
        {effectiveView === "editor" && editorClip && (
          <EditorView
            link={link}
            settings={settings}
            clip={editorClip}
            lastEvent={lastEvent}
            onBack={() => setView("library")}
          />
        )}
      </main>
    </div>
  );
}
