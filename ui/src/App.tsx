import { useEffect, useState } from "react";
import { Clapperboard, Film, House, Scissors, Settings } from "lucide-react";
import { BrandTile } from "./components/BrandMark";
import { useDaemon } from "./lib/useDaemon";
import { applyTheme, type ThemeId } from "./lib/theme";
import { HomeView } from "./views/HomeView";
import { SettingsView } from "./views/SettingsView";

type ViewId = "home" | "settings";

const NAV: { id: string; view?: ViewId; label: string; icon: typeof House }[] = [
  { id: "home", view: "home", label: "Home", icon: House },
  { id: "settings", view: "settings", label: "Settings", icon: Settings },
  { id: "library", label: "Library", icon: Film },
  { id: "editor", label: "Editor", icon: Scissors },
];

export default function App() {
  const { link, stats, clips, settings, hotkeyStatus, lastEvent } = useDaemon();
  const [view, setView] = useState<ViewId>("home");

  // The daemon persists the theme id in config.json; follow it on attach/change.
  useEffect(() => {
    if (settings?.theme_id) applyTheme(settings.theme_id as ThemeId);
  }, [settings?.theme_id]);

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
            if (item.view) {
              const active = view === item.view;
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-current={active ? "page" : undefined}
                  onClick={() => setView(item.view!)}
                  className={
                    "flex h-10 items-center gap-2.5 rounded-[10px] px-3 text-[13.5px] font-medium transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] " +
                    (active ? "bg-panel text-ink" : "text-muted hover:text-ink")
                  }
                >
                  <Icon size={17} strokeWidth={1.8} />
                  {item.label}
                </button>
              );
            }
            return (
              <div
                key={item.id}
                aria-disabled="true"
                className="flex h-10 items-center gap-2.5 rounded-[10px] px-3 text-[13.5px] text-muted"
                title="Arrives in the next slice"
              >
                <Icon size={17} strokeWidth={1.8} />
                <span className="flex-1 text-left">{item.label}</span>
                <span className="text-[10.5px] uppercase tracking-[0.08em] text-muted">Soon</span>
              </div>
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
        {view === "home" ? (
          <HomeView link={link} stats={stats} clips={clips} lastEvent={lastEvent} />
        ) : (
          <SettingsView
            link={link}
            stats={stats}
            settings={settings}
            hotkeyStatus={hotkeyStatus}
            lastEvent={lastEvent}
          />
        )}
      </main>
    </div>
  );
}
