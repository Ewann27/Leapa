import { Clapperboard, Film, House, Scissors, Settings } from "lucide-react";
import { BrandTile } from "./components/BrandMark";
import { useDaemon } from "./lib/useDaemon";
import { HomeView } from "./views/HomeView";

const NAV = [
  { id: "home", label: "Home", icon: House, ready: true },
  { id: "settings", label: "Settings", icon: Settings, ready: false },
  { id: "library", label: "Library", icon: Film, ready: false },
  { id: "editor", label: "Editor", icon: Scissors, ready: false },
] as const;

export default function App() {
  const { link, stats, clips, lastEvent } = useDaemon();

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
            if (item.id === "home") {
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-current="page"
                  className="flex h-10 items-center gap-2.5 rounded-[10px] bg-panel px-3 text-[13.5px] font-medium text-ink"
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
                title="Arrives in a later slice"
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
        <HomeView link={link} stats={stats} clips={clips} lastEvent={lastEvent} />
      </main>
    </div>
  );
}
