"use client";

import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { indexAt, magnetPoint, springSamples, wedgeMid } from "./wheel-math";

type Category = "convert" | "tools" | "actions";
type Session = { file: number; category: Category; cx: number; cy: number; hover: number; px: number; py: number };

const FILES = ["photo.png", "clip.mp4", "report.pdf", "song.flac"];

/** Labels mirror crates/entropy-core/src/capabilities.rs for image files. */
const WHEELS: Record<Category, { title: string; hint: string; items: string[] }> = {
  convert: { title: "CONVERT", hint: "Shift", items: ["WebP", "JPG", "PNG", "AVIF", "BMP", "PDF"] },
  tools: { title: "TOOLS", hint: "Ctrl", items: ["Compress", "Resize", "Crop", "Rotate", "Strip Metadata"] },
  actions: { title: "FILE ACTIONS", hint: "Alt", items: ["Share", "Copy", "Move", "Copy Path", "Rename", "Duplicate"] },
};

const CATEGORY_BY_KEY: Record<string, Category> = { "1": "convert", "2": "tools", "3": "actions" };
const WHEEL_HALF = 110;
const DRAG_THRESHOLD = 6;

function categoryFromModifiers(e: { shiftKey: boolean; ctrlKey: boolean; altKey: boolean }): Category {
  if (e.shiftKey) return "convert";
  if (e.ctrlKey) return "tools";
  if (e.altKey) return "actions";
  return "convert";
}

/** Name of the file the action would produce. Demo only: nothing is written. */
function resultName(file: string, category: Category, item: string): string | null {
  if (category === "actions") return null;
  const base = file.replace(/\.[^.]+$/, "");
  if (category === "convert") {
    const ext = item.toLowerCase();
    const name = `${base}.${ext}`;
    return name === file ? `${base}-converted.${ext}` : name;
  }
  return `${base}-${item.toLowerCase().replace(/ /g, "-")}.png`;
}

export function RadialDemo() {
  const [created, setCreated] = useState<string[]>([]);
  const [session, setSession] = useState<Session | null>(null);
  const [announce, setAnnounce] = useState("");
  const wheelRef = useRef<HTMLDivElement>(null);
  const sessionRef = useRef<Session | null>(null);
  sessionRef.current = session;

  // Spring bloom via WAAPI; reduced-motion users get no animation at all.
  useEffect(() => {
    if (!session || !wheelRef.current) return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const keyframes = springSamples(0.55, 1).map((scale, i, arr) => ({
      transform: `scale(${scale})`,
      opacity: Math.min(1, scale),
      offset: i / (arr.length - 1),
    }));
    const anim = wheelRef.current.animate(keyframes, { duration: 520, easing: "linear" });
    return () => anim.cancel();
    // Re-run only when a new wheel opens, not on every hover change.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session?.file]);

  // Keyboard and pointer both open the wheel; move focus so arrows/Enter/Esc reach it.
  useEffect(() => {
    if (session) wheelRef.current?.focus({ preventScroll: true });
    // Only when a wheel opens; focus must not jump on every hover update.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session?.file]);

  const openWheel = (file: number, category: Category, cx: number, cy: number) => {
    setSession({ file, category, cx, cy, hover: 0, px: cx, py: cy });
    setAnnounce(`${WHEELS[category].title} wheel for ${FILES[file]}. Use arrow keys, then Enter.`);
  };

  const finish = (s: Session) => {
    const item = WHEELS[s.category].items[s.hover];
    const name = resultName(FILES[s.file], s.category, item);
    setSession(null);
    if (name === null) {
      setAnnounce(`${item} selected for ${FILES[s.file]}. Demo only: no file was changed.`);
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
    const shell = target.closest("[data-demo-shell]") as HTMLElement;
    const rect = shell.getBoundingClientRect();
    let started = false;

    const move = (ev: PointerEvent) => {
      if (!started) {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) <= DRAG_THRESHOLD) return;
        started = true;
        openWheel(index, categoryFromModifiers(ev), ev.clientX - rect.left, ev.clientY - rect.top);
        return;
      }
      const s = sessionRef.current;
      if (!s) return;
      const category = categoryFromModifiers(ev);
      const count = WHEELS[category].items.length;
      const dx = ev.clientX - rect.left - s.cx;
      const dy = ev.clientY - rect.top - s.cy;
      const hit = indexAt(dx, dy, count, WHEEL_HALF);
      const hover = hit < 0 ? s.hover : hit;
      const pull = hit < 0 ? { x: dx, y: dy } : magnetPoint(dx, dy, hit, count, 0.25);
      setSession({ ...s, category, hover, px: s.cx + pull.x, py: s.cy + pull.y });
    };

    const up = (ev: PointerEvent) => {
      target.removeEventListener("pointermove", move);
      target.removeEventListener("pointerup", up);
      target.removeEventListener("pointercancel", up);
      if (!started) return;
      const s = sessionRef.current;
      if (!s) return;
      const category = categoryFromModifiers(ev);
      const hit = indexAt(ev.clientX - rect.left - s.cx, ev.clientY - rect.top - s.cy, WHEELS[category].items.length, WHEEL_HALF);
      if (hit < 0) return cancel();
      finish({ ...s, category, hover: hit });
    };

    target.addEventListener("pointermove", move);
    target.addEventListener("pointerup", up);
    target.addEventListener("pointercancel", up);
  };

  const onRowKey = (index: number) => (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      openWheel(index, "convert", 0, 0);
    }
  };

  const onWheelKey = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!session) return;
    const count = WHEELS[session.category].items.length;
    if (e.key === "Escape") {
      e.preventDefault();
      cancel();
    } else if (e.key in CATEGORY_BY_KEY) {
      const category = CATEGORY_BY_KEY[e.key];
      setSession({ ...session, category, hover: 0 });
      setAnnounce(`${WHEELS[category].title} selected.`);
    } else if (e.key === "ArrowRight" || e.key === "ArrowDown" || (e.key === "Tab" && !e.shiftKey)) {
      e.preventDefault();
      setSession({ ...session, hover: (session.hover + 1) % count });
    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp" || (e.key === "Tab" && e.shiftKey)) {
      e.preventDefault();
      setSession({ ...session, hover: (session.hover - 1 + count) % count });
    } else if (e.key === "Enter") {
      e.preventDefault();
      finish(session);
    }
  };

  const rows = [...FILES, ...created];
  const activeItems = session ? WHEELS[session.category].items : [];

  return (
    <section aria-labelledby="demo-heading" className="space-y-4">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 id="demo-heading" className="text-xl font-semibold">Try the wheel</h2>
        <p className="text-sm text-[var(--muted)]">Interactive demo. Nothing is converted on this page.</p>
      </div>
      <div data-demo-shell className="relative overflow-hidden rounded-lg border border-[var(--line)] bg-[var(--surface)]">
        <div className="flex flex-wrap items-center gap-2 border-b border-[var(--line)] px-4 py-2 text-xs text-[var(--muted)]">
          <span className="font-mono">~/Pictures/Holiday</span>
          <span className="sm:ml-auto">
            Hold <span className="keycap">Shift</span> convert · <span className="keycap">Ctrl</span> tools ·{" "}
            <span className="keycap">Alt</span> actions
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
                  <span className="h-6 w-6 rounded-[3px] border border-[var(--line)] bg-[var(--raised)]" aria-hidden="true" />
                  <span>{name}</span>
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
            aria-label={`${WHEELS[session.category].title} for ${FILES[session.file]}`}
            tabIndex={0}
            onKeyDown={onWheelKey}
            className="absolute z-10 rounded-full"
            style={{
              width: WHEEL_HALF * 2,
              height: WHEEL_HALF * 2,
              left: session.cx - WHEEL_HALF,
              top: session.cy - WHEEL_HALF,
              background: "var(--raised)",
              border: "1px solid var(--line)",
            }}
          >
            {activeItems.map((label, i) => {
              const mid = wedgeMid(i, activeItems.length);
              const r = WHEEL_HALF * 0.8;
              const active = i === session.hover;
              return (
                <button
                  key={label}
                  type="button"
                  role="menuitemradio"
                  aria-checked={active}
                  tabIndex={-1}
                  onClick={() => finish({ ...session, hover: i })}
                  className="absolute w-24 -translate-x-1/2 -translate-y-1/2 rounded px-1 py-0.5 text-center text-xs font-medium"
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
              <span>{WHEELS[session.category].title}</span>
              <span>{WHEELS[session.category].hint}</span>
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
