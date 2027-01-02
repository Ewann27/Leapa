import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { Check, ChevronDown } from "lucide-react";

// ---- Layout primitives ----------------------------------------------------

export function Card({
  title,
  description,
  children,
  className,
}: {
  title?: string;
  description?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <section className={"card p-5 " + (className ?? "")}>
      {title && (
        <div className="mb-1">
          <h2 className="font-display text-[14px] font-semibold">{title}</h2>
          {description && <p className="mt-1 text-[12.5px] leading-relaxed text-muted">{description}</p>}
        </div>
      )}
      <div className="mt-1.5 flex flex-col gap-1">{children}</div>
    </section>
  );
}

export type PillKind = "live" | "segment" | "restart" | "saved";

const PILL: Record<PillKind, { label: string; dot: string }> = {
  live: { label: "Applies immediately", dot: "bg-success" },
  segment: { label: "Applies next segment", dot: "bg-accent" },
  restart: { label: "Applies on next restart", dot: "bg-warning" },
  saved: { label: "Saved", dot: "bg-muted" },
};

export function Pill({ kind }: { kind: PillKind }) {
  const p = PILL[kind];
  return (
    <span
      className="inline-flex shrink-0 items-center gap-1.5 rounded-full bg-panel px-2 py-0.5 text-[10.5px] text-muted"
      title={p.label}
    >
      <span className={"h-1.5 w-1.5 rounded-full " + p.dot} aria-hidden="true" />
      {p.label}
    </span>
  );
}

export function Row({
  label,
  description,
  pill,
  children,
  stacked,
}: {
  label: string;
  description?: string;
  pill?: PillKind;
  children: ReactNode;
  /** Control renders below the label (sliders, wide lists). */
  stacked?: boolean;
}) {
  if (stacked) {
    return (
      <div className="py-3">
        <div className="flex items-center gap-2">
          <span className="text-[13.5px] font-medium">{label}</span>
          {pill && <Pill kind={pill} />}
        </div>
        {description && <p className="mt-1 text-[12px] leading-relaxed text-muted">{description}</p>}
        <div className="mt-3">{children}</div>
      </div>
    );
  }
  return (
    <div className="flex items-center justify-between gap-6 py-3">
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[13.5px] font-medium">{label}</span>
          {pill && <Pill kind={pill} />}
        </div>
        {description && <p className="mt-1 text-[12px] leading-relaxed text-muted">{description}</p>}
      </div>
      <div className="flex shrink-0 items-center gap-2">{children}</div>
    </div>
  );
}

// ---- Toggle ---------------------------------------------------------------

export function Toggle({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={
        "relative h-[22px] w-[40px] shrink-0 rounded-full transition-[transform,background-color] duration-150 ease-out active:scale-[0.97] disabled:opacity-40 " +
        (checked ? "bg-accent" : "bg-line")
      }
    >
      <span
        className={
          "absolute top-[3px] left-[3px] h-4 w-4 rounded-full bg-white shadow-sm transition-transform duration-150 ease-out " +
          (checked ? "translate-x-[18px]" : "translate-x-0")
        }
      />
    </button>
  );
}

// ---- Segmented ------------------------------------------------------------

export function Segmented<T extends string | number>({
  value,
  options,
  onChange,
  disabled,
}: {
  value: T;
  options: readonly { value: T; label: string; disabled?: boolean }[];
  onChange: (v: T) => void;
  disabled?: boolean;
}) {
  return (
    <div
      className="inline-flex items-center gap-1 rounded-[10px] bg-panel p-1"
      role="radiogroup"
    >
      {options.map((o) => {
        const active = o.value === value;
        return (
          <button
            key={String(o.value)}
            type="button"
            role="radio"
            aria-checked={active}
            disabled={disabled || o.disabled}
            onClick={() => !active && onChange(o.value)}
            className={
              "h-8 rounded-[7px] px-3 text-[12.5px] font-medium transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] disabled:opacity-40 " +
              (active ? "bg-accent text-[color:var(--c-accent-ink)]" : "text-muted hover:text-ink")
            }
          >
            {o.label}
          </button>
        );
      })}
    </div>
  );
}

// ---- Slider (thumb stretches 1.12x while dragging) ------------------------

export function Slider({
  value,
  min,
  max,
  step,
  onCommit,
  label,
  disabled,
}: {
  value: number;
  min: number;
  max: number;
  step: number;
  onCommit: (v: number) => void;
  label: string;
  disabled?: boolean;
}) {
  // Local draft while dragging / keyboard-tuning. The 1 Hz Stats/Snapshot
  // stream keeps updating `value` from the daemon; while a draft exists the
  // thumb follows the draft only, so remote updates can never snap it back.
  const [draft, setDraft] = useState<number | null>(null);
  const draftRef = useRef<number | null>(null);
  const valueRef = useRef(value);
  valueRef.current = value;
  const interacting = useRef(false);
  const settleTimer = useRef<number | null>(null);

  const setDraftBoth = (v: number | null) => {
    draftRef.current = v;
    setDraft(v);
  };
  const armSettle = () => {
    if (settleTimer.current) window.clearTimeout(settleTimer.current);
    settleTimer.current = window.setTimeout(() => {
      setDraftBoth(null);
    }, 2500);
  };

  // Clear the committed draft once the server value catches up.
  useEffect(() => {
    if (draft !== null && !interacting.current && value === draft) {
      if (settleTimer.current) window.clearTimeout(settleTimer.current);
      setDraftBoth(null);
    }
  }, [value, draft]);
  useEffect(
    () => () => {
      if (settleTimer.current) window.clearTimeout(settleTimer.current);
    },
    [],
  );

  const shown = draft ?? value;
  const pct = Math.max(0, Math.min(100, ((shown - min) / Math.max(1e-9, max - min)) * 100));

  const finish = () => {
    if (!interacting.current) return;
    interacting.current = false;
    const v = draftRef.current;
    if (v !== null && v !== valueRef.current) {
      onCommit(v);
      // Hold the draft until the daemon echoes the new value (or 2.5 s), so
      // the thumb never flickers back to the stale value on release.
      armSettle();
    } else if (draftRef.current !== null && valueRef.current === draftRef.current) {
      setDraftBoth(null);
    }
  };

  return (
    <input
      type="range"
      aria-label={label}
      className="range"
      min={min}
      max={max}
      step={step}
      value={shown}
      disabled={disabled}
      style={{ ["--pct" as string]: `${pct}%` }}
      onPointerDown={(e) => {
        interacting.current = true;
        setDraftBoth(Number(e.currentTarget.value));
      }}
      onChange={(e) => {
        interacting.current = true;
        setDraftBoth(Number(e.target.value));
      }}
      onPointerUp={finish}
      onPointerCancel={finish}
      onLostPointerCapture={() => {
        // Pointer released outside the input still ends the drag.
        if (interacting.current) finish();
      }}
      onKeyUp={(e) => {
        if (
          ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "PageUp", "PageDown"].includes(
            e.key,
          )
        ) {
          finish();
        }
      }}
      onBlur={() => {
        if (interacting.current) finish();
      }}
    />
  );
}

// ---- Dropdown (180 ms ease-out in, 144 ms out, scales 0.95 from trigger) --

export type DropdownOption<T extends string | number> = {
  value: T;
  label: string;
  hint?: string;
  disabled?: boolean;
};

export function Dropdown<T extends string | number>({
  value,
  options,
  onChange,
  label,
  minWidth = 168,
  disabled,
  placeholder,
}: {
  value: T | null;
  options: DropdownOption<T>[];
  onChange: (v: T) => void;
  label: string;
  minWidth?: number;
  disabled?: boolean;
  placeholder?: string;
}) {
  const [open, setOpen] = useState(false);
  const [closing, setClosing] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const timer = useRef<number | null>(null);
  const current = options.find((o) => o.value === value);
  const listId = useId();

  const show = () => {
    if (timer.current) window.clearTimeout(timer.current);
    setClosing(false);
    setOpen(true);
  };
  const hide = () => {
    if (!open || closing) return;
    setClosing(true);
    timer.current = window.setTimeout(() => {
      setOpen(false);
      setClosing(false);
    }, 144); // exits 20% shorter than the 180 ms enter
  };

  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) hide();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") hide();
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  });
  useEffect(
    () => () => {
      if (timer.current) window.clearTimeout(timer.current);
    },
    [],
  );

  return (
    <div className="relative" ref={rootRef}>
      <button
        type="button"
        aria-label={label}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listId}
        disabled={disabled}
        onClick={() => (open ? hide() : show())}
        className="flex h-9 items-center justify-between gap-2 rounded-[10px] bg-panel px-3 text-[13px] text-ink transition-[transform,background-color] duration-150 ease-out hover:bg-line active:scale-[0.97] disabled:opacity-40"
        style={{ minWidth }}
      >
        <span className="truncate">{current ? current.label : (placeholder ?? "—")}</span>
        <ChevronDown
          size={14}
          strokeWidth={1.8}
          className={"shrink-0 text-muted transition-transform duration-150 ease-out " + (open ? "rotate-180" : "")}
        />
      </button>
      {open && (
        <div
          id={listId}
          role="listbox"
          aria-label={label}
          className={
            "absolute right-0 z-30 mt-1.5 max-h-72 min-w-full overflow-y-auto rounded-[12px] bg-panel p-1.5 shadow-xl shadow-black/30 " +
            (closing ? "menu-out" : "menu-in")
          }
          style={{ transformOrigin: "top right" }}
        >
          {options.map((o, i) => {
            const selected = o.value === value;
            return (
              <button
                key={String(o.value)}
                type="button"
                role="option"
                aria-selected={selected}
                disabled={o.disabled}
                onClick={() => {
                  if (!o.disabled) onChange(o.value);
                  hide();
                }}
                className={
                  "stagger-in flex w-full items-center justify-between gap-3 rounded-[8px] px-2.5 py-2 text-left text-[13px] transition-colors duration-150 ease-out hover:bg-line disabled:opacity-40 disabled:hover:bg-transparent " +
                  (selected ? "text-ink" : "text-ink")
                }
                style={{ animationDelay: closing ? undefined : `${i * 30}ms` }}
              >
                <span className="min-w-0">
                  <span className="block truncate">{o.label}</span>
                  {o.hint && <span className="mt-0.5 block text-[11.5px] text-muted">{o.hint}</span>}
                </span>
                {selected && <Check size={14} strokeWidth={2} className="shrink-0 text-accent" />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

// ---- Numeric field --------------------------------------------------------

export function NumberField({
  value,
  min,
  max,
  step,
  onCommit,
  label,
  suffix,
  width = 84,
  disabled,
}: {
  value: number;
  min: number;
  max: number;
  step: number;
  onCommit: (v: number) => void;
  label: string;
  suffix?: string;
  width?: number;
  disabled?: boolean;
}) {
  // While the field is focused (typing) or a committed value is still in
  // flight, remote 1 Hz updates must not overwrite the local draft.
  const [text, setText] = useState(String(value));
  const [focused, setFocused] = useState(false);
  const [pending, setPending] = useState<number | null>(null);
  const settleTimer = useRef<number | null>(null);

  useEffect(() => {
    if (pending !== null) {
      if (value === pending) {
        if (settleTimer.current) window.clearTimeout(settleTimer.current);
        setPending(null);
      }
      return;
    }
    if (!focused) setText(String(value));
  }, [value, focused, pending]);
  useEffect(
    () => () => {
      if (settleTimer.current) window.clearTimeout(settleTimer.current);
    },
    [],
  );

  const commit = () => {
    setFocused(false);
    const n = Number(text);
    if (!Number.isFinite(n)) {
      setText(String(value));
      return;
    }
    const clamped = Math.max(min, Math.min(max, Math.round(n / step) * step));
    setText(String(clamped));
    if (clamped !== value) {
      setPending(clamped);
      onCommit(clamped);
      if (settleTimer.current) window.clearTimeout(settleTimer.current);
      settleTimer.current = window.setTimeout(() => setPending(null), 2500);
    }
  };
  return (
    <span className="inline-flex items-center gap-1.5">
      <input
        type="number"
        aria-label={label}
        className="field h-9 rounded-[10px] bg-panel px-2.5 text-right text-[13px] tabular-nums"
        style={{ width }}
        min={min}
        max={max}
        step={step}
        value={text}
        disabled={disabled}
        onFocus={() => setFocused(true)}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") (e.target as HTMLInputElement).blur();
          if (e.key === "Escape") {
            setText(String(value));
            setFocused(false);
            (e.target as HTMLInputElement).blur();
          }
        }}
      />
      {suffix && <span className="text-[12px] text-muted">{suffix}</span>}
    </span>
  );
}

// ---- Hotkey capture button ------------------------------------------------

const MODIFIER_KEYS = new Set(["Control", "Alt", "Shift", "Meta"]);

export function comboFromEvent(e: KeyboardEvent): string | null {
  if (e.metaKey) return null; // Win key combos are reserved by Windows
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("ctrl");
  if (e.altKey) mods.push("alt");
  if (e.shiftKey) mods.push("shift");
  const k = e.key;
  if (MODIFIER_KEYS.has(k)) return null;
  let key = "";
  if (/^[a-zA-Z]$/.test(k)) key = k.toLowerCase();
  else if (/^[0-9]$/.test(k)) key = k;
  else if (/^F([1-9]|1[0-2])$/.test(k)) key = k.toLowerCase();
  else if (k === " ") key = "space";
  else return null;
  if (mods.length === 0) return null;
  return [...mods, key].join("+");
}

export function HotkeyButton({
  combo,
  action,
  onCapture,
}: {
  combo: string;
  action: string;
  onCapture: (combo: string) => void;
}) {
  const [recording, setRecording] = useState(false);
  useEffect(() => {
    if (!recording) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setRecording(false);
        return;
      }
      if (MODIFIER_KEYS.has(e.key)) {
        if (e.ctrlKey || e.altKey || e.shiftKey) return; // waiting for the main key
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      const next = comboFromEvent(e);
      if (next) {
        setRecording(false);
        onCapture(next);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [recording, onCapture]);

  return (
    <button
      type="button"
      aria-label={`Change ${action} shortcut`}
      onClick={() => setRecording((r) => !r)}
      onBlur={() => setRecording(false)}
      className={
        "flex h-9 min-w-[132px] items-center justify-center rounded-[10px] px-3 text-[12.5px] transition-[transform,background-color,color] duration-150 ease-out active:scale-[0.97] " +
        (recording ? "bg-accent-soft text-ink" : "bg-panel text-ink hover:bg-line")
      }
    >
      {recording ? (
        <span className="text-muted">Press keys…</span>
      ) : (
        <span className="tabular-nums">{combo || "Not set"}</span>
      )}
    </button>
  );
}
