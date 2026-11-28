import { forwardRef, useId, useImperativeHandle, useLayoutEffect, useRef } from "react";
import { clamp, coeffs, kick, num, reducedMotion, register, SUBSTEP } from "@/lib/glassLoop";
import { LUCIDE } from "./lucide";
import { sectorPath } from "./geometry";
import "@/styles/glass.css";

export type WheelItem = { label: string; icon: string };

type Props = {
  items: readonly WheelItem[];
  /** Index highlighted when the wheel opens. */
  start: number;
  label: string;
  onSelect?: (i: number) => void;
  onPick?: (i: number) => void;
  /** Play the opening (scale + opacity) on first mount too, e.g. for a wheel that pops up. */
  animateOpen?: boolean;
};

/** For hosts that drive the wheel themselves (e.g. while dragging a file over it). */
export type GlassWheelHandle = {
  /** Slice under a viewport point, or -1 (hub or outside). */
  idxAt(clientX: number, clientY: number): number;
  select(i: number): void;
  selected(): number;
  /** Press feedback: lift the selected slice. */
  press(on: boolean): void;
};

const TAU = Math.PI * 2;

type Geo = {
  view: number; rIn: number; rOut: number; hubR: number; gap: number; corner: number; lift: number; pressLift: number;
  contentR: number; iconDy: number; labelDy: number; iconSize: number; labelSize: number; labelLine: number;
  rim: number; shadowDy: number; shadowBlur: number; glowBlur: number;
  response: number; zeta: number; pressResponse: number; openResponse: number; openScale: number;
};
const GEO_TOKENS: Record<keyof Geo, string> = {
  view: "--wheel-view", rIn: "--wheel-r-in", rOut: "--wheel-r-out", hubR: "--wheel-hub-r", gap: "--wheel-gap",
  corner: "--wheel-corner", lift: "--wheel-lift", pressLift: "--wheel-press-lift", contentR: "--wheel-content-r",
  iconDy: "--wheel-icon-dy", labelDy: "--wheel-label-dy", iconSize: "--wheel-icon-size", labelSize: "--wheel-label-size",
  labelLine: "--wheel-label-line", rim: "--wheel-rim-width", shadowDy: "--wl-shadow-dy", shadowBlur: "--wl-shadow-blur",
  glowBlur: "--wl-sel-glow-blur", response: "--wheel-response", zeta: "--wheel-zeta",
  pressResponse: "--wheel-press-response", openResponse: "--wheel-open-response", openScale: "--wheel-open-scale",
};
function readGeo(el: Element): Geo {
  return Object.fromEntries(Object.entries(GEO_TOKENS).map(([k, token]) => [k, num(el, token)])) as Geo;
}

/** Slice `i` is centred on twelve o'clock plus i slices, clockwise. */
const centerOf = (i: number, n: number) => -Math.PI / 2 + (i * TAU) / n;

/** One highlight whose angle and width are both sprung; it glides between slices. */
class WheelController {
  ang = 0; av = 0; wid = 1; wv = 0; pr = 0; pv = 0; ptgt = 0; o = 0; ov = 0;
  ta = 0; tw = 1; sel = 0;
  constructor(
    private g: SVGGElement,
    private paths: SVGPathElement[],
    private labels: SVGElement[],
    public n: number,
    start: number,
    public geo: Geo,
    private onSelect?: (i: number) => void,
    open = false,
  ) {
    this.o = open ? 0 : 1;
    this.sel = clamp(start, 0, n - 1);
    this.ang = this.ta = centerOf(this.sel, n);
    this.wid = this.tw = TAU / n;
    this.updateText();
    this.render();
  }
  updateText() {
    this.labels.forEach((el) => el.classList.toggle("on", Number(el.dataset.i) === this.sel));
  }
  select(i: number) {
    i = ((i % this.n) + this.n) % this.n;
    if (i === this.sel) return;
    this.sel = i;
    const c = centerOf(i, this.n);
    this.ta = c + TAU * Math.round((this.ang - c) / TAU);
    this.updateText();
    this.onSelect?.(i);
    kick();
  }
  render() {
    const g = this.geo, p = this.pr;
    const d = sectorPath(this.ang, this.wid, g.rIn, g.rOut + g.lift + g.pressLift * p, g.gap, g.corner);
    for (const path of this.paths) path.setAttribute("d", d);
    this.g.setAttribute("transform", `scale(${(g.openScale + (1 - g.openScale) * clamp(this.o, 0, 1.1)).toFixed(4)})`);
    this.g.setAttribute("opacity", clamp(this.o, 0, 1).toFixed(3));
  }
  step(dt: number) {
    const g = this.geo;
    const c = coeffs(g.response, g.zeta), pc = coeffs(g.pressResponse, 1), oc = coeffs(g.openResponse, 1);
    let t = dt;
    if (reducedMotion()) {
      this.ang = this.ta; this.av = 0; this.wid = this.tw; this.wv = 0; this.pr = this.ptgt; this.pv = 0; this.o = 1; this.ov = 0;
    } else {
      while (t > 1e-9) {
        const s = Math.min(SUBSTEP, t); t -= s;
        this.av += (-c.k * (this.ang - this.ta) - c.c * this.av) * s; this.ang += this.av * s;
        this.wv += (-c.k * (this.wid - this.tw) - c.c * this.wv) * s; this.wid += this.wv * s;
        this.pv += (-pc.k * (this.pr - this.ptgt) - pc.c * this.pv) * s; this.pr += this.pv * s;
        this.ov += (-oc.k * (this.o - 1) - oc.c * this.ov) * s; this.o += this.ov * s;
      }
    }
    const rest = Math.abs(this.ang - this.ta) < 0.0004 && Math.abs(this.av) < 0.004 && Math.abs(this.wid - this.tw) < 0.0004 &&
      Math.abs(this.wv) < 0.004 && Math.abs(this.pr - this.ptgt) < 0.001 && Math.abs(this.pv) < 0.01 &&
      Math.abs(this.o - 1) < 0.001 && Math.abs(this.ov) < 0.01;
    if (rest) { this.ang = this.ta; this.wid = this.tw; this.pr = this.ptgt; this.o = 1; this.av = this.wv = this.pv = this.ov = 0; }
    this.render();
    return !rest;
  }
}

/** One line, or two split at the space nearest the middle when the label is wider than its slice. */
function labelLines(label: string, n: number, g: Geo): string[] {
  const room = n === 1 ? g.contentR * 2 : 2 * g.contentR * Math.sin(Math.PI / n) * 0.8;
  if (label.length * g.labelSize * 0.55 <= room || !label.includes(" ")) return [label];
  const mid = label.length / 2;
  let cut = -1;
  for (let i = 0; i < label.length; i++) if (label[i] === " " && (cut < 0 || Math.abs(i - mid) < Math.abs(cut - mid))) cut = i;
  return [label.slice(0, cut), label.slice(cut + 1)];
}

// Spec values; replaced by the tokens on mount.
const DEFAULT_GEO: Geo = {
  view: 680, rIn: 145, rOut: 304, hubR: 138, gap: 3, corner: 14, lift: 10, pressLift: 4,
  contentR: 215, iconDy: -25, labelDy: 25, iconSize: 52, labelSize: 21, labelLine: 23,
  rim: 1.5, shadowDy: 9, shadowBlur: 12, glowBlur: 14,
  response: 0.16, zeta: 1, pressResponse: 0.12, openResponse: 0.18, openScale: 0.94,
};

export const GlassWheel = forwardRef<GlassWheelHandle, Props>(function GlassWheel({ items, start, label, onSelect, onPick, animateOpen }, ref) {
  const uid = useId().replace(/:/g, "");
  const svg = useRef<SVGSVGElement>(null);
  const group = useRef<SVGGElement>(null);
  const glow = useRef<SVGPathElement>(null);
  const hilite = useRef<SVGPathElement>(null);
  const ctrl = useRef<WheelController | null>(null);
  const built = useRef(false);
  const cb = useRef({ onSelect, onPick });
  cb.current = { onSelect, onPick };
  const n = items.length;
  const key = items.map((i) => i.label).join("|");
  const geo = useRef<Geo>(DEFAULT_GEO);

  useLayoutEffect(() => {
    const el = svg.current!;
    geo.current = readGeo(el);
    const labelEls = Array.from(el.querySelectorAll<SVGElement>("[data-i]"));
    const c = new WheelController(group.current!, [glow.current!, hilite.current!], labelEls, n, start, geo.current, (i) => cb.current.onSelect?.(i), built.current || !!animateOpen);
    built.current = true;
    ctrl.current = c;
    const off = register(c);
    kick();
    return () => { off(); ctrl.current = null; };
  }, [key]);

  const idxAtPoint = (clientX: number, clientY: number) => {
    const c = ctrl.current;
    if (!c || !svg.current) return -1;
    const r = svg.current.getBoundingClientRect(), k = c.geo.view / r.width;
    const dx = (clientX - (r.left + r.width / 2)) * k, dy = (clientY - (r.top + r.height / 2)) * k;
    if (Math.hypot(dx, dy) < c.geo.hubR) return -1;
    if (c.n === 1) return 0;
    let a = Math.atan2(dy, dx) + Math.PI / 2;
    a = ((a % TAU) + TAU) % TAU;
    return Math.round(a / (TAU / c.n)) % c.n;
  };
  const idxAt = (e: React.PointerEvent) => idxAtPoint(e.clientX, e.clientY);
  useImperativeHandle(ref, () => ({
    idxAt: idxAtPoint,
    select: (i) => ctrl.current?.select(i),
    selected: () => ctrl.current?.sel ?? -1,
    press(on) {
      const c = ctrl.current;
      if (!c) return;
      c.ptgt = on ? 1 : 0;
      kick();
    },
  }));
  const pick = () => { const c = ctrl.current; if (c) cb.current.onPick?.(c.sel); };

  const g = geo.current;
  const half = g.view / 2;
  const shadow = `url(#${uid}s)`;
  return (
    <svg
      ref={svg}
      className="gwheel"
      viewBox={`${-half} ${-half} ${g.view} ${g.view}`}
      role="group"
      aria-label={label}
      tabIndex={0}
      onPointerMove={(e) => { const i = idxAt(e); if (i >= 0) ctrl.current?.select(i); }}
      onPointerDown={(e) => {
        const i = idxAt(e); const c = ctrl.current;
        if (i < 0 || !c) return;
        try { svg.current!.setPointerCapture(e.pointerId); } catch { /* best-effort */ }
        c.select(i); c.ptgt = 1; kick();
      }}
      onPointerUp={(e) => {
        const c = ctrl.current;
        if (c?.ptgt) { c.ptgt = 0; pick(); kick(); }
        try { svg.current!.releasePointerCapture(e.pointerId); } catch { /* best-effort */ }
      }}
      onPointerCancel={() => { if (ctrl.current) { ctrl.current.ptgt = 0; kick(); } }}
      onKeyDown={(e) => {
        const c = ctrl.current;
        if (!c) return;
        const k = e.key;
        if (k === "ArrowRight" || k === "ArrowDown") { e.preventDefault(); e.stopPropagation(); c.select(c.sel + 1); }
        else if (k === "ArrowLeft" || k === "ArrowUp") { e.preventDefault(); e.stopPropagation(); c.select(c.sel - 1); }
        else if (k === "Enter" || k === " ") {
          e.preventDefault(); e.stopPropagation(); pick(); c.ptgt = 1; kick();
          setTimeout(() => { c.ptgt = 0; kick(); }, 120);
        }
      }}
    >
      <defs>
        <linearGradient id={`${uid}w`} gradientUnits="userSpaceOnUse" x1="0" y1={-g.rOut} x2="0" y2={g.rOut}>
          <stop offset="0" className="gw-stop-wedge-top" />
          <stop offset="1" className="gw-stop-wedge-bottom" />
        </linearGradient>
        <linearGradient id={`${uid}h`} gradientUnits="userSpaceOnUse" x1="0" y1={-g.hubR} x2="0" y2={g.hubR}>
          <stop offset="0" className="gw-stop-hub-top" />
          <stop offset="1" className="gw-stop-hub-bottom" />
        </linearGradient>
        <linearGradient id={`${uid}l`} x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" className="gw-stop-sel-top" />
          <stop offset="1" className="gw-stop-sel-bottom" />
        </linearGradient>
        <filter id={`${uid}s`} x="-20%" y="-20%" width="140%" height="150%">
          <feDropShadow className="gw-shadow" dx="0" dy={g.shadowDy} stdDeviation={g.shadowBlur} />
        </filter>
        <filter id={`${uid}g`} x="-50%" y="-50%" width="200%" height="200%">
          <feGaussianBlur stdDeviation={g.glowBlur} />
        </filter>
      </defs>
      <g ref={group} opacity="0">
        <g filter={shadow}>
          {items.map((it, i) => (
            <path key={it.label} className="gw-wedge" style={{ fill: `url(#${uid}w)` }} d={sectorPath(centerOf(i, n), TAU / n, g.rIn, g.rOut, g.gap, g.corner)} />
          ))}
        </g>
        {/* The selection: one glowing slice that glides between wedges. */}
        <path ref={glow} className="gw-glow" filter={`url(#${uid}g)`} />
        <path ref={hilite} className="gw-sel" style={{ fill: `url(#${uid}l)` }} />
        <circle className="gw-hub" r={g.hubR} filter={shadow} style={{ fill: `url(#${uid}h)` }} />
        <g>
          {items.map((it, i) => {
            const c = centerOf(i, n);
            const x = n === 1 ? 0 : g.contentR * Math.cos(c);
            const y = n === 1 ? -g.contentR : g.contentR * Math.sin(c);
            const lines = labelLines(it.label, n, g);
            const shift = ((lines.length - 1) * g.labelLine) / 2;
            const iy = y + g.iconDy - shift, s = g.iconSize / 24;
            return (
              <g key={it.label} role="img" aria-label={it.label}>
                <g className="gw-icon" data-i={i} transform={`translate(${(x - g.iconSize / 2).toFixed(2)} ${(iy - g.iconSize / 2).toFixed(2)}) scale(${s.toFixed(4)})`} fill="none" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" dangerouslySetInnerHTML={{ __html: LUCIDE[it.icon] ?? LUCIDE.file }} />
                <text className="gw-label" data-i={i} x={x.toFixed(2)} y={(y + g.labelDy - shift).toFixed(2)}>
                  {lines.map((line, k) => (
                    <tspan key={k} x={x.toFixed(2)} dy={k === 0 ? 0 : g.labelLine}>{line}</tspan>
                  ))}
                </text>
              </g>
            );
          })}
        </g>
      </g>
    </svg>
  );
});
