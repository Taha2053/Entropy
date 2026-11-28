import { useEffect, useLayoutEffect, useRef, type ReactNode } from "react";
import { clamp, coeffs, kick, num, reducedMotion, register, SUBSTEP } from "@/lib/glassLoop";
import { GLASS_ICONS } from "./icons";
import "@/styles/glass.css";

export type SegTab<T extends string> = { id: T; label: ReactNode; icon?: string; badge?: string };

type Props<T extends string> = {
  tabs: readonly SegTab<T>[];
  value: T;
  onChange: (id: T) => void;
  label: string;
  small?: boolean;
  /** Lay the tabs out on this many lines (site addition; the spec bar is one line). */
  rows?: number;
  controls?: string;
  /** Extra class on the track, e.g. the wheel window's bar. */
  className?: string;
  /** Icon markup by key; defaults to the glass icon set. */
  icons?: Record<string, string>;
};

type Params = {
  response: number; zeta: number; stretch: number; stretchY: number; stretchSpeed: number;
  press: number; pressResponse: number; glow: number; clear: number; rubber: number;
  lookahead: number; dragThreshold: number; velocityWindow: number; releaseStale: number;
};

function readParams(el: Element): Params {
  return {
    response: num(el, "--seg-response"), zeta: num(el, "--seg-zeta"), stretch: num(el, "--seg-stretch"),
    stretchY: num(el, "--seg-stretch-y"), stretchSpeed: num(el, "--seg-stretch-speed"), press: num(el, "--seg-press"),
    pressResponse: num(el, "--seg-press-response"), glow: num(el, "--seg-glow"), clear: num(el, "--seg-clear"),
    rubber: num(el, "--seg-rubber"), lookahead: num(el, "--seg-lookahead"), dragThreshold: num(el, "--seg-drag-threshold"),
    velocityWindow: num(el, "--seg-velocity-window"), releaseStale: num(el, "--seg-release-stale"),
  };
}

type Down = { startX: number; onSel: boolean; moved: boolean; grab: number; xs: { t: number; x: number }[] };

/** The lab's `Seg`, verbatim math; React owns the markup and aria state. */
class SegController {
  n: number; idx: number; pad = 4; slotW = 100;
  x = 0; v = 0; tx = 0; s = 1; sv = 0; ts = 1;
  /* Site addition for a two-line bar: rows of equal slots; y uses the same spring as x. */
  cols: number; slotH = 0; y = 0; vy = 0; ty = 0;
  dragging = false; down: Down | null = null; nearest = -1;
  p: Params;
  private slots: HTMLElement[];
  constructor(private root: HTMLElement, private sel: HTMLElement, idx: number, private onPick: (i: number) => void, public rows = 1) {
    this.slots = Array.from(root.querySelectorAll<HTMLElement>("[role=tab]"));
    this.n = this.slots.length;
    this.cols = Math.ceil(this.n / rows);
    this.idx = idx;
    this.p = readParams(root);
    this.measure();
    this.place();
    this.render();
  }
  measure() {
    this.pad = parseFloat(getComputedStyle(this.root).getPropertyValue("--seg-pad")) || 4;
    this.slotW = (this.root.clientWidth - this.pad * 2) / this.cols;
    this.sel.style.width = this.slotW + "px";
    if (this.rows > 1) {
      this.slotH = this.slots[0]?.offsetHeight ?? 0;
      this.sel.style.height = this.slotH + "px";
    }
  }
  colX(i: number) { return (i % this.cols) * this.slotW; }
  rowY(i: number) { return Math.floor(i / this.cols) * this.slotH; }
  place() {
    this.x = this.tx = this.colX(this.idx);
    this.y = this.ty = this.rowY(this.idx);
  }
  resize() {
    this.measure();
    this.place();
    this.render();
  }
  /** Pointer position in the track's own layout pixels (the host may be CSS-scaled). */
  local(clientX: number, clientY: number) {
    const r = this.root.getBoundingClientRect();
    const k = r.width / (this.root.offsetWidth || r.width || 1);
    return { x: (clientX - r.left) / k, y: (clientY - r.top) / k };
  }
  slotAt(clientX: number, clientY = 0) {
    const p = this.local(clientX, clientY);
    const col = clamp(Math.floor((p.x - this.pad) / this.slotW), 0, this.cols - 1);
    const row = this.rows > 1 ? clamp(Math.floor((p.y - this.pad) / this.slotH), 0, this.rows - 1) : 0;
    return clamp(row * this.cols + col, 0, this.n - 1);
  }
  setTarget(i: number, notify = true) {
    i = clamp(i, 0, this.n - 1);
    const prev = this.idx;
    this.idx = i;
    this.tx = this.colX(i);
    this.ty = this.rowY(i);
    if (notify && i !== prev) this.onPick(i);
    if (reducedMotion()) { this.x = this.tx; this.v = 0; this.y = this.ty; this.vy = 0; this.render(); return; }
    kick();
  }
  rubber(d: number) { return (1 - 1 / ((d * this.p.rubber) / this.slotW + 1)) * this.slotW; }
  onDown(e: PointerEvent) {
    if (e.button !== 0) return;
    // Dragging the capsule is a single-row gesture; a two-line bar picks by press only.
    const onSel = this.rows === 1 && this.slotAt(e.clientX) === clamp(Math.round(this.x / this.slotW), 0, this.n - 1);
    this.down = { startX: e.clientX, onSel, moved: false, grab: 0, xs: [] };
    try { this.root.setPointerCapture(e.pointerId); } catch { /* capture is best-effort */ }
    if (onSel) this.ts = this.p.press;
    kick();
  }
  onMove(e: PointerEvent) {
    const d = this.down;
    if (!d) return;
    const px = this.local(e.clientX, e.clientY).x;
    if (!d.moved && d.onSel && Math.abs(e.clientX - d.startX) > this.p.dragThreshold) {
      d.moved = true; this.dragging = true;
      d.grab = px - this.pad - (this.x + this.slotW / 2);
    }
    if (!this.dragging) return;
    let x = px - this.pad - this.slotW / 2 - d.grab;
    const max = (this.n - 1) * this.slotW;
    if (x < 0) x = -this.rubber(-x); else if (x > max) x = max + this.rubber(x - max);
    this.x = x;
    d.xs.push({ t: e.timeStamp, x });
    while (d.xs.length > 2 && e.timeStamp - d.xs[0].t > this.p.velocityWindow) d.xs.shift();
    kick();
  }
  onUp(e: PointerEvent, cancelled: boolean) {
    const d = this.down;
    if (!d) return;
    this.down = null; this.ts = 1;
    try { this.root.releasePointerCapture(e.pointerId); } catch { /* capture is best-effort */ }
    if (cancelled) { this.dragging = false; this.setTarget(this.idx); return; }
    if (this.dragging) {
      const xs = d.xs;
      let v = 0;
      if (xs.length > 1 && e.timeStamp - xs[xs.length - 1].t < this.p.releaseStale) {
        const a = xs[0], b = xs[xs.length - 1];
        if (b.t > a.t) v = (b.x - a.x) / ((b.t - a.t) / 1000);
      }
      this.dragging = false; this.v = v;
      const proj = this.x + v * this.p.lookahead;
      this.setTarget(clamp(Math.round(proj / this.slotW), 0, this.n - 1));
    } else {
      this.setTarget(this.slotAt(e.clientX, e.clientY));
    }
  }
  render() {
    const p = this.p;
    const st = (clamp(Math.abs(this.v) / p.stretchSpeed, 0, 1) * p.stretch) / 100;
    const sx = (1 + st) * this.s, sy = (1 - st * p.stretchY) * this.s;
    this.sel.style.transform = `translate3d(${this.x.toFixed(2)}px,${this.y.toFixed(2)}px,0) scale(${sx.toFixed(4)},${sy.toFixed(4)})`;
    const lift = clamp((this.s - 1) / Math.max(p.press - 1, 0.001), 0, 1);
    this.sel.style.setProperty("--lift", lift.toFixed(3));
    const spd = clamp(Math.abs(this.v) / p.stretchSpeed, 0, 1);
    this.sel.style.setProperty("--glow", p.glow.toFixed(3));
    this.sel.style.setProperty("--clear", p.clear.toFixed(3));
    this.sel.style.setProperty("--glowo", clamp(p.glow * (0.45 + 0.35 * lift + 0.5 * spd), 0, 1).toFixed(3));
    const nearest = clamp(
      (this.rows > 1 ? Math.round(this.y / (this.slotH || 1)) * this.cols : 0) + clamp(Math.round(this.x / this.slotW), 0, this.cols - 1),
      0,
      this.n - 1,
    );
    if (nearest !== this.nearest) {
      this.nearest = nearest;
      this.slots.forEach((b, i) => b.classList.toggle("on", i === nearest));
    }
  }
  step(dt: number) {
    const c = coeffs(this.p.response, this.p.zeta), pc = coeffs(this.p.pressResponse, 1);
    let t = dt;
    if (reducedMotion()) { this.x = this.tx; this.v = 0; this.y = this.ty; this.vy = 0; this.s = this.ts; this.sv = 0; }
    else {
      while (t > 1e-9) {
        const h = Math.min(SUBSTEP, t); t -= h;
        if (!this.dragging) { const a = -c.k * (this.x - this.tx) - c.c * this.v; this.v += a * h; this.x += this.v * h; }
        const ay = -c.k * (this.y - this.ty) - c.c * this.vy; this.vy += ay * h; this.y += this.vy * h;
        const pa = -pc.k * (this.s - this.ts) - pc.c * this.sv; this.sv += pa * h; this.s += this.sv * h;
      }
    }
    const rest = !this.dragging && Math.abs(this.x - this.tx) < 0.05 && Math.abs(this.v) < 0.5 && Math.abs(this.s - this.ts) < 0.0008 && Math.abs(this.sv) < 0.02 &&
      Math.abs(this.y - this.ty) < 0.05 && Math.abs(this.vy) < 0.5;
    if (rest) { this.x = this.tx; this.v = 0; this.y = this.ty; this.vy = 0; this.s = this.ts; this.sv = 0; }
    this.render();
    return !rest;
  }
}

export function Seg<T extends string>({ tabs, value, onChange, label, small, rows = 1, controls, className, icons = GLASS_ICONS }: Props<T>) {
  const root = useRef<HTMLDivElement>(null);
  const sel = useRef<HTMLDivElement>(null);
  const ctrl = useRef<SegController | null>(null);
  const index = Math.max(0, tabs.findIndex((t) => t.id === value));
  const latest = useRef({ tabs, onChange });
  latest.current = { tabs, onChange };

  useLayoutEffect(() => {
    const el = root.current!;
    const c = new SegController(el, sel.current!, index, (i) => latest.current.onChange(latest.current.tabs[i].id), rows);
    ctrl.current = c;
    const off = register(c);
    const ro = new ResizeObserver(() => c.resize());
    ro.observe(el);
    const down = (e: PointerEvent) => c.onDown(e);
    const move = (e: PointerEvent) => c.onMove(e);
    const up = (e: PointerEvent) => c.onUp(e, false);
    const cancel = (e: PointerEvent) => c.onUp(e, true);
    el.addEventListener("pointerdown", down);
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointercancel", cancel);
    return () => {
      off(); ro.disconnect();
      el.removeEventListener("pointerdown", down);
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointercancel", cancel);
      ctrl.current = null;
    };
    // The controller is rebuilt only when the set of tabs changes; value changes go through setTarget.
  }, [tabs.length, rows]);

  // Controlled value: external changes move the selector without re-notifying.
  useEffect(() => {
    const c = ctrl.current;
    if (c && c.idx !== index) c.setTarget(index, false);
  }, [index]);

  const onKey = (e: React.KeyboardEvent) => {
    const c = ctrl.current;
    if (!c) return;
    let i = c.idx;
    if (e.key === "ArrowRight") i += 1;
    else if (e.key === "ArrowLeft") i -= 1;
    else if (e.key === "ArrowDown" && c.rows > 1) i += c.cols;
    else if (e.key === "ArrowUp" && c.rows > 1) i -= c.cols;
    else if (e.key === "Home") i = 0;
    else if (e.key === "End") i = c.n - 1;
    else return;
    e.preventDefault();
    e.stopPropagation();
    i = clamp(i, 0, c.n - 1);
    c.setTarget(i);
    root.current?.querySelectorAll<HTMLElement>("[role=tab]")[i]?.focus();
  };

  return (
    <div
      className={["seg", small && "small", rows > 1 && "multi", className].filter(Boolean).join(" ")}
      style={{ "--cols": Math.ceil(tabs.length / rows) } as React.CSSProperties}
      role="tablist"
      aria-label={label}
      ref={root}
      onKeyDown={onKey}
    >
      <div className="sel" aria-hidden="true" ref={sel}>
        <i className="glow" />
      </div>
      {tabs.map((t, i) => (
        <button
          key={t.id}
          type="button"
          role="tab"
          className="seg-tab"
          aria-selected={i === index}
          aria-controls={controls}
          tabIndex={i === index ? 0 : -1}
          onClick={(e) => e.detail === 0 && ctrl.current?.setTarget(i)}
        >
          {t.icon && (
            <svg className="ic" viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" dangerouslySetInnerHTML={{ __html: icons[t.icon] ?? "" }} />
          )}
          {t.label}
          {t.badge && <span className="badge">{t.badge}</span>}
          <i className="sep" aria-hidden="true" />
        </button>
      ))}
    </div>
  );
}
