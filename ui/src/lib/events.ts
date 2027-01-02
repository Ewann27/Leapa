import { useEffect, useRef } from "react";
import type { IpcEvent } from "../ipc";

export type DaemonEventRecord = { evt: IpcEvent; seq: number };

/**
 * Drain every daemon event in order (not just the latest one). The shell can
 * forward several events inside one React batch (e.g. Snapshot + FolderPicked),
 * so reading a single "lastEvent" slot drops intermediate events and leaves
 * pending UI states (like the folder-picker spinner) stuck forever.
 *
 * Events that were already in the feed when the view mounted are considered
 * seen; only events appended afterwards are delivered.
 */
export function useEventFeed(events: DaemonEventRecord[], onEvent: (evt: IpcEvent) => void) {
  const cbRef = useRef(onEvent);
  cbRef.current = onEvent;
  const lastSeq = useRef(events.length > 0 ? events[events.length - 1].seq : 0);
  useEffect(() => {
    for (const rec of events) {
      if (rec.seq > lastSeq.current) {
        lastSeq.current = rec.seq;
        cbRef.current(rec.evt);
      }
    }
  }, [events]);
}
