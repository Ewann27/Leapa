import { useEffect, useRef, useState } from "react";
import {
  fetchDaemonState,
  listenDaemonEvents,
  type ClipSummary,
  type DaemonSettings,
  type DaemonStats,
  type HotkeyStatus,
  type IpcEvent,
} from "../ipc";

export type DaemonLink = {
  connected: boolean;
  lastError: string | null;
};

/**
 * Live daemon link: caches the shell's state, listens for forwarded
 * `IpcEvent`s (`leapa://event`) and polls the link every 1.5 s so the offline →
 * connected transition shows up even while the daemon is not running.
 */
export function useDaemon() {
  const [link, setLink] = useState<DaemonLink>({ connected: false, lastError: null });
  const [stats, setStats] = useState<DaemonStats | null>(null);
  const [clips, setClips] = useState<ClipSummary[]>([]);
  const [settings, setSettings] = useState<DaemonSettings | null>(null);
  const [hotkeyStatus, setHotkeyStatus] = useState<HotkeyStatus[]>([]);
  const [lastEvent, setLastEvent] = useState<{ evt: IpcEvent; seq: number } | null>(null);
  const seqRef = useRef(0);

  useEffect(() => {
    let alive = true;
    let unlisten: (() => void) | null = null;

    const refresh = async () => {
      const s = await fetchDaemonState();
      if (!alive || !s) return;
      setLink({ connected: s.connected, lastError: s.last_error });
      if (s.stats) setStats(s.stats);
      setClips(s.clips);
      if (s.settings) setSettings(s.settings);
      setHotkeyStatus(s.hotkey_status ?? []);
    };
    void refresh();

    void listenDaemonEvents((evt) => {
      if (!alive) return;
      seqRef.current += 1;
      setLastEvent({ evt, seq: seqRef.current });
      if ("Snapshot" in evt) {
        setStats(evt.Snapshot.stats);
        setClips(evt.Snapshot.clips);
        setSettings(evt.Snapshot.settings);
        setHotkeyStatus(evt.Snapshot.hotkey_status ?? []);
        setLink({ connected: true, lastError: null });
      } else if ("Stats" in evt) {
        setStats(evt.Stats);
        setLink({ connected: true, lastError: null });
      } else if ("ClipSaved" in evt) {
        void fetchDaemonState().then((s) => {
          if (alive && s) setClips(s.clips);
        });
      }
    }).then((u) => {
      if (alive) unlisten = u;
      else u();
    });

    const iv = window.setInterval(() => void refresh(), 1500);
    return () => {
      alive = false;
      window.clearInterval(iv);
      unlisten?.();
    };
  }, []);

  return { link, stats, clips, settings, hotkeyStatus, lastEvent };
}
