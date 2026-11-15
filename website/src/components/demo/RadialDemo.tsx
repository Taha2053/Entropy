"use client";

import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { indexAt, magnetPoint, springSamples, wedgeMid } from "./wheel-math";

type Category = "convert" | "tools" | "actions";
type Session = { file: number; category: Category; cx: number; cy: number; hover: number; px: number; py: number };
/** `suffix` mirrors OperationOptions::output_suffix in crates/entropy-core/src/jobs.rs; null = no single output file. */
type Tool = { label: string; suffix: string | null };
type Kind = { convert: string[]; tools: Tool[] };

const COMPRESS: Tool = { label: "Compress", suffix: "compressed" };
const TRIM: Tool = { label: "Trim", suffix: "trimmed" };
const STRIP: Tool = { label: "Strip Metadata", suffix: "metadata_removed" };

/** Wheel items mirror crates/entropy-core/src/capabilities.rs. The source format is left out of Convert. */
const KINDS: Record<string, Kind> = {
  png: {
    convert: ["WebP", "JPG", "PNG", "HEIC", "TIFF", "AVIF", "BMP", "PDF"],
    tools: [COMPRESS, { label: "Resize", suffix: "resized" }, { label: "Crop", suffix: "cropped" }, { label: "Rotate", suffix: "rotated" }, STRIP],
  },
  mp4: {
    convert: ["MP4", "MOV", "MKV", "WebM", "AVI", "WMV", "GIF", "MP3"],
    tools: [COMPRESS, TRIM, { label: "Extract Audio", suffix: null }, { label: "Mute Audio", suffix: "audio_removed" }, { label: "Extract Frames", suffix: null }],
  },
  pdf: {
    convert: ["DOCX", "PAGES", "PPTX", "XLSX", "JPG", "PNG", "EPUB", "TXT", "MD"],
    tools: [{ label: "Organize PDF", suffix: "organized" }, COMPRESS, { label: "Rotate Pages", suffix: null }, { label: "Split", suffix: null }, { label: "Merge", suffix: null }],
  },
  flac: {
    convert: ["MP3", "M4A", "WAV", "FLAC", "OGG", "Opus", "AIFF", "WMA"],
    tools: [COMPRESS, TRIM, { label: "Bitrate", suffix: "bitrate_changed" }, STRIP],
  },
};

const ACTIONS = ["Share", "Float Shelf", "Copy", "Move", "Copy Path", "Terminal", "Rename", "Duplicate"];
const FILES = ["photo.png", "clip.mp4", "report.pdf", "song.flac"];
const TITLES: Record<Category, string> = { convert: "CONVERT", tools: "TOOLS", actions: "FILE ACTIONS" };
const HINTS: Record<Category, string> = { convert: "Shift", tools: "Ctrl", actions: "Alt" };
const CATEGORY_BY_KEY: Record<string, Category> = { "1": "convert", "2": "tools", "3": "actions" };
const WHEEL_HALF = 140;
const DRAG_THRESHOLD = 6;

const split = (file: string) => {
  const dot = file.lastIndexOf(".");
  return { stem: file.slice(0, dot), ext: file.slice(dot + 1) };
};

function itemsFor(file: number, category: Category): string[] {
  const { ext } = split(FILES[file]);
  if (category === "actions") return ACTIONS;
  if (category === "tools") return KINDS[ext].tools.map((t) => t.label);
  return KINDS[ext].convert.filter((f) => f.toLowerCase() !== ext);
}

/** Modifiers win, as in the app; without one the picker's category is used (touch has no modifiers). */
function categoryFromModifiers(e: { shiftKey: boolean; ctrlKey: boolean; altKey: boolean }, fallback: Category): Category {
  if (e.shiftKey) return "convert";
  if (e.ctrlKey) return "tools";
  if (e.altKey) return "actions";
  return fallback;
}

/** File name the real app would publish beside the source; null when the demo cannot show one file. */
function resultName(file: string, category: Category, item: string): string | null {
  const { stem, ext } = split(file);
  if (category === "convert") {
    const slug = item === "JPG" ? "jpg" : item.toLowerCase();
    return `${stem}_converted_${slug}.${slug}`;
  }
  if (category === "tools") {
    const suffix = KINDS[ext].tools.find((t) => t.label === item)?.suffix;
    return suffix ? `${stem}_${suffix}.${ext}` : null;
  }
  return null;
}

export function RadialDemo() {
  const [created, setCreated] = useState<string[]>([]);
  const [session, setSession] = useState<Session | null>(null);
  const [announce, setAnnounce] = useState("");
  const [picked, setPicked] = useState<Category>("convert");
  const wheelRef = useRef<HTMLDivElement>(null);
  const shellRef = useRef<HTMLDivElement>(null);
  const sessionRef = useRef<Session | null>(null);
  sessionRef.current = session;

  // A new wheel: spring bloom (skipped for reduced motion) and focus, so keys reach it.
  useEffect(() => {
    const wheel = wheelRef.current;
    if (!session || !wheel) return;
    wheel.focus({ preventScroll: true });
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const keyframes = springSamples(0.55, 1).map((scale, i, arr) => ({
      transform: `scale(${scale})`,
      opacity: Math.min(1, scale),
      offset: i / (arr.length - 1),
    }));
    const anim = wheel.animate(keyframes, { duration: 520, easing: "linear" });
    return () => anim.cancel();
    // Only when a wheel opens, not on every hover change.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session?.file]);

  const openWheel = (file: number, category: Category, x: number, y: number) => {
    const shell = shellRef.current!.getBoundingClientRect();
    // Keep the wheel inside the demo window, as the app keeps it on screen.
    const clamp = (v: number, max: number) => Math.min(Math.max(v, WHEEL_HALF), Math.max(WHEEL_HALF, max - WHEEL_HALF));
    const cx = clamp(x, shell.width);
    const cy = clamp(y, shell.height);
    setSession({ file, category, cx, cy, hover: 0, px: cx, py: cy });
    setAnnounce(`${TITLES[category]} wheel for ${FILES[file]}. Use arrow keys, then Enter.`);
  };

  const finish = (s: Session) => {
    const item = itemsFor(s.file, s.category)[s.hover];
    const name = resultName(FILES[s.file], s.category, item);
    setSession(null);
    if (name === null) {
      setAnnounce(`${item} chosen for ${FILES[s.file]}. Demo only: no file was changed.`);
      return;
    }
    setCreated((prev) => (prev.includes(name) ? prev : [...prev, name]));
    setAnnounce(`${name} created beside ${FILES[s.file]}. Demo only: nothing was converted.`);
  };

  const cancel = () => {
    setSession(null);
    setAnnounce("Cancelled. Nothing changed.");
  };

  const onRowPointerDown = (index: number) => (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return;
    const target = e.currentTarget;
    target.setPointerCapture(e.pointerId);
    const startX = e.clientX;
    const startY = e.clientY;
    const rect = shellRef.current!.getBoundingClientRect();
    let started = false;

    const move = (ev: PointerEvent) => {
      if (!started) {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) <= DRAG_THRESHOLD) return;
        started = true;
        openWheel(index, categoryFromModifiers(ev, picked), ev.clientX - rect.left, ev.clientY - rect.top);
        return;
      }
      const s = sessionRef.current;
      if (!s) return;
      const category = categoryFromModifiers(ev, picked);
      const count = itemsFor(s.file, category).length;
      const dx = ev.clientX - rect.left - s.cx;
      const dy = ev.clientY - rect.top - s.cy;
      const hit = indexAt(dx, dy, count, WHEEL_HALF);
      const pull = hit < 0 ? { x: dx, y: dy } : magnetPoint(dx, dy, hit, count, 0.25);
      setSession({ ...s, category, hover: hit < 0 ? -1 : hit, px: s.cx + pull.x, py: s.cy + pull.y });
    };

    const up = (ev: PointerEvent) => {
      target.removeEventListener("pointermove", move);
      target.removeEventListener("pointerup", up);
      target.removeEventListener("pointercancel", up);
      if (!started) return;
      const s = sessionRef.current;
      if (!s) return;
      const category = categoryFromModifiers(ev, picked);
      const hit = ev.type === "pointercancel" ? -1 : indexAt(ev.clientX - rect.left - s.cx, ev.clientY - rect.top - s.cy, itemsFor(s.file, category).length, WHEEL_HALF);
      if (hit < 0) return cancel();
      finish({ ...s, category, hover: hit });
    };

    target.addEventListener("pointermove", move);
    target.addEventListener("pointerup", up);
    target.addEventListener("pointercancel", up);
  };

  const onRowKey = (index: number) => (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (e.key !== "Enter" && e.key !== " ") return;
    e.preventDefault();
    const row = e.currentTarget.getBoundingClientRect();
    const shell = shellRef.current!.getBoundingClientRect();
    openWheel(index, picked, shell.width / 2, row.top - shell.top + row.height / 2);
  };

  const onWheelKey = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!session) return;
    const count = itemsFor(session.file, session.category).length;
    const at = Math.max(session.hover, 0);
    if (e.key === "Escape") {
      e.preventDefault();
      cancel();
    } else if (e.key in CATEGORY_BY_KEY) {
      const category = CATEGORY_BY_KEY[e.key];
      setSession({ ...session, category, hover: 0 });
      setAnnounce(`${TITLES[category]} selected.`);
    } else if (e.key === "ArrowRight" || e.key === "ArrowDown" || (e.key === "Tab" && !e.shiftKey)) {
      e.preventDefault();
      setSession({ ...session, hover: (at + 1) % count });
    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp" || (e.key === "Tab" && e.shiftKey)) {
      e.preventDefault();
      setSession({ ...session, hover: (at - 1 + count) % count });
    } else if (e.key === "Enter" && session.hover >= 0) {
      e.preventDefault();
      finish(session);
    }
  };

  const rows = [...FILES, ...created];
  const items = session ? itemsFor(session.file, session.category) : [];

  return (
    <section aria-labelledby="demo-heading" className="space-y-4">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 id="demo-heading" className="text-xl font-semibold">Try the wheel</h2>
        <p className="text-sm text-[var(--muted)]">Interactive demo. Nothing is converted on this page.</p>
      </div>
      <div
        ref={shellRef}
        className="relative overflow-hidden rounded-lg border border-[var(--line)] bg-[var(--surface)]"
        style={{ minHeight: WHEEL_HALF * 2 + 16 }}
      >
        <div className="flex flex-wrap items-center gap-2 border-b border-[var(--line)] px-4 py-2 text-xs text-[var(--muted)]">
          <span className="font-mono">~/Downloads</span>
          <span className="flex items-center gap-1.5 sm:ml-auto" role="radiogroup" aria-label="Wheel">
            {(["convert", "tools", "actions"] as const).map((c) => (
              <button
                key={c}
                type="button"
                role="radio"
                aria-checked={picked === c}
                onClick={() => setPicked(c)}
                className={`keycap whitespace-nowrap ${picked === c ? "!border-[var(--accent)] !text-[var(--text)]" : ""}`}
              >
                <span className="hidden sm:inline">{HINTS[c]} </span>
                {c === "actions" ? "Actions" : c === "tools" ? "Tools" : "Convert"}
              </button>
            ))}
          </span>
        </div>
        <ul role="list">
          {rows.map((name, i) => {
            const original = i < FILES.length;
            return (
              <li key={name} className="border-b border-[var(--line)] last:border-b-0">
                <button
                  type="button"
                  onPointerDown={original ? onRowPointerDown(i) : undefined}
                  onKeyDown={original ? onRowKey(i) : undefined}
                  disabled={!original}
                  aria-label={original ? `${name}. Press Enter to open the wheel.` : `${name}, created by this demo`}
                  className="flex w-full touch-none select-none items-center gap-3 px-4 py-3 text-left font-mono text-sm hover:bg-[var(--raised)] disabled:hover:bg-transparent"
                >
                  <span className="h-6 w-6 shrink-0 rounded-[3px] border border-[var(--line)] bg-[var(--raised)]" aria-hidden="true" />
                  <span className="truncate">{name}</span>
                  {original ? null : <span className="ml-auto text-xs text-[var(--done)]">created</span>}
                </button>
              </li>
            );
          })}
        </ul>

        {session ? (
          <div
            ref={wheelRef}
            role="menu"
            aria-label={`${TITLES[session.category]} for ${FILES[session.file]}`}
            tabIndex={-1}
            onKeyDown={onWheelKey}
            onBlur={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget)) setSession(null);
            }}
            className="absolute z-10 rounded-full outline-none"
            style={{
              width: WHEEL_HALF * 2,
              height: WHEEL_HALF * 2,
              left: session.cx - WHEEL_HALF,
              top: session.cy - WHEEL_HALF,
              background: "var(--raised)",
              border: "1px solid var(--line)",
            }}
          >
            {items.map((label, i) => {
              const mid = wedgeMid(i, items.length);
              const active = i === session.hover;
              // Magnetic pull: the hovered label leans out toward the pointer's wedge.
              const r = WHEEL_HALF * (active ? 0.8 : 0.74);
              return (
                <button
                  key={label}
                  type="button"
                  role="menuitemradio"
                  aria-checked={active}
                  tabIndex={-1}
                  onClick={() => finish({ ...session, hover: i })}
                  className="absolute -translate-x-1/2 -translate-y-1/2 whitespace-nowrap rounded px-1.5 py-0.5 text-center text-xs font-medium transition-[left,top] duration-100 motion-reduce:transition-none"
                  style={{
                    left: WHEEL_HALF + Math.cos(mid) * r,
                    top: WHEEL_HALF + Math.sin(mid) * r,
                    color: active ? "#fff" : "var(--text)",
                    background: active ? "var(--accent)" : "transparent",
                  }}
                >
                  {label}
                </button>
              );
            })}
            <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center font-mono text-[11px] text-[var(--muted)]">
              <span className="text-[var(--text)]">{TITLES[session.category]}</span>
              <span>{HINTS[session.category]}</span>
            </div>
            <span
              aria-hidden="true"
              className="pointer-events-none absolute h-2 w-2 -translate-x-1/2 -translate-y-1/2 rounded-full bg-[var(--accent)]"
              style={{ left: session.px - session.cx + WHEEL_HALF, top: session.py - session.cy + WHEEL_HALF }}
            />
          </div>
        ) : null}
      </div>
      <p aria-live="polite" className="min-h-[1.5rem] text-sm text-[var(--muted)]">
        {announce}
      </p>
      <p className="text-xs text-[var(--muted)]">
        Keyboard: Enter opens the wheel on a file. Arrows or Tab move, 1–3 switch category, Enter confirms, Esc cancels.
      </p>
    </section>
  );
}
