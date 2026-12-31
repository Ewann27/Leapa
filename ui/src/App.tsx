import { ipc, type IpcEvent } from "./ipc";

export default function App() {
  return (
    <main className="flex h-screen flex-col bg-canvas text-ink">
      <header className="border-b border-white/10 p-4 text-lg font-semibold">
        Leapa — Instant Replay
      </header>
      <section className="flex flex-1 items-center justify-center gap-4">
        <button
          className="rounded bg-accent px-4 py-2 font-medium text-white"
          onClick={() => void ipc.startBuffer()}
        >
          Start Buffer
        </button>
        <button
          className="rounded border border-white/20 px-4 py-2"
          onClick={() => void ipc.stopBuffer()}
        >
          Stop
        </button>
      </section>
      <footer className="p-4 text-sm text-white/60">Scaffold UI — engine not yet wired.</footer>
    </main>
  );
}

// Silence unused import in scaffold; real listener wiring happens with the engine slice.
export type _Listener = (e: IpcEvent) => void;
