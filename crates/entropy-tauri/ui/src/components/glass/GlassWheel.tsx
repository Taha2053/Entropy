import { forwardRef, useId, useImperativeHandle, useLayoutEffect, useRef } from "react";
import { clamp, coeffs, kick, num, reducedMotion, register, SUBSTEP } from "@/lib/glassLoop";
import { GLASS_ICONS } from "./icons";
import { sectorPath } from "./geometry";
import "@/styles/glass.css";

export type WheelItem = { label: string; icon: string };

type Props = {
  items: readonly WheelItem[];
  /** Index highlighted when the wheel opens. */
  start: number;
  /** Small mono line under the hub title (e.g. a file size). */
  hubSub?: string;
  label: string;
  onSelect?: (i: number) => void;
  onPick?: (i: number) => void;
  /** Play the opening (scale + opacity) on first mount too, e.g. for a wheel that pops up. */
  animateOpen?: boolean;
  /** Host-specific orientation; native hit zones start at twelve o'clock. */
  angleOffset?: number;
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
const VIEW = 340;

type Geo = {
  rIn: number; rOut: number; labelR: number; hubR: number; lift: number; pressLift: number; inset: number; gap: number;
  response: number; zeta: number; pressResponse: number; openResponse: number; openScale: number;
};
function readGeo(el: Element): Geo {
  return {
    rIn: num(el, "--wheel-r-in"), rOut: num(el, "--wheel-r-out"), labelR: num(el, "--wheel-label-r"), hubR: num(el, "--wheel-hub-r"),
    lift: num(el, "--wheel-lift"), pressLift: num(el, "--wheel-press-lift"), inset: num(el, "--wheel-inset"), gap: num(el, "--wheel-gap"),
    response: num(el, "--wheel-response"), zeta: num(el, "--wheel-zeta"), pressResponse: num(el, "--wheel-press-response"),
    openResponse: num(el, "--wheel-open-response"), openScale: num(el, "--wheel-open-scale"),
  };
}

/** The lab's `Wheel`, verbatim math: one highlight whose angle and width are both sprung. */
class WheelController {
  ang = 0; av = 0; wid = 1; wv = 0; pr = 0; pv = 0; ptgt = 0; o = 0; ov = 0;
  ta = 0; tw = 1; sel = 0;
  constructor(
    private g: SVGGElement,
    private rim: SVGPathElement,
    private labels: SVGElement[],
    private hubT: SVGTextElement,
    public n: number,
    start: number,
    private names: readonly string[],
    public geo: Geo,
    private onSelect?: (i: number) => void,
    open = false,
    private angleOffset = 0,
  ) {
    // Like the lab: the first build appears at rest, later rebuilds play the opening.
    this.o = open ? 0 : 1;
    this.sel = clamp(start, 0, n - 1);
    this.ang = this.ta = this.center(this.sel);
    this.wid = this.tw = TAU / n;
    this.updateText();
    this.render();
  }
  center(i: number) { return -Math.PI / 2 + this.angleOffset + (i * TAU) / this.n; }
  updateText() {
    this.labels.forEach((el) => el.classList.toggle("on", Number(el.dataset.i) === this.sel));
    this.hubT.textContent = this.names[this.sel];
  }
  select(i: number) {
    i = ((i % this.n) + this.n) % this.n;
    if (i === this.sel) return;
    this.sel = i;
    const c = this.center(i);
    this.ta = c + TAU * Math.round((this.ang - c) / TAU);
    this.updateText();
    this.onSelect?.(i);
    kick();
  }
  render() {
    const g = this.geo, p = this.pr;
    // Lift: a 3px lift at rest (outer edge pushed past R_OUT), 2px more while pressed.
    const d = sectorPath(this.ang, this.wid, g.rIn - g.pressLift * p, g.rOut + g.lift + g.pressLift * p, g.inset, g.gap);
    this.rim.setAttribute("d", d);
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

function lightStops(el: Element) {
  const raw = getComputedStyle(el).getPropertyValue("--wheel-light-stops").replace(/["']/g, "");
  return raw.split(",").map((s) => s.trim().split(/\s+/).map(Number) as [number, number]);
}

export const GlassWheel = forwardRef<GlassWheelHandle, Props>(function GlassWheel({ items, start, hubSub, label, onSelect, onPick, animateOpen, angleOffset = 0 }, ref) {
  const uid = useId().replace(/:/g, "");
  const svg = useRef<SVGSVGElement>(null);
  const group = useRef<SVGGElement>(null);
  const rim = useRef<SVGPathElement>(null);
  const hubT = useRef<SVGTextElement>(null);
  const radial = useRef<SVGRadialGradientElement>(null);
  const ctrl = useRef<WheelController | null>(null);
  const built = useRef(false);
  const cb = useRef({ onSelect, onPick });
  cb.current = { onSelect, onPick };
  const n = items.length;
  const key = items.map((i) => i.label).join("|");

  // Geometry for the static markup comes from the same tokens, read once on mount (SSR-safe defaults = spec values).
  const geo = useRef<Geo>({ rIn: 58, rOut: 152, labelR: 109, hubR: 50, lift: 3, pressLift: 2, inset: 4, gap: 5, response: 0.16, zeta: 1, pressResponse: 0.12, openResponse: 0.18, openScale: 0.94 });

  useLayoutEffect(() => {
    const el = svg.current!;
    geo.current = readGeo(el);
    // Light stops come from tokens.
    const grad = radial.current!;
    grad.replaceChildren(
      ...lightStops(el).map(([off, op]) => {
        const s = document.createElementNS("http://www.w3.org/2000/svg", "stop");
        s.setAttribute("offset", String(off));
        s.setAttribute("style", `stop-color: var(--glow-color); stop-opacity: ${op}`);
        return s;
      }),
    );
    grad.setAttribute("r", String(num(el, "--wheel-light-r")));
    const labelEls = Array.from(el.querySelectorAll<SVGElement>("[data-i]"));
    const c = new WheelController(group.current!, rim.current!, labelEls, hubT.current!, n, start, items.map((i) => i.label), geo.current, (i) => cb.current.onSelect?.(i), built.current || !!animateOpen, angleOffset);
    built.current = true;
    ctrl.current = c;
    const off = register(c);
    kick();
    return () => { off(); ctrl.current = null; };
  }, [key, angleOffset]);

  const idxAtPoint = (clientX: number, clientY: number) => {
    const c = ctrl.current;
    if (!c || !svg.current) return -1;
    const r = svg.current.getBoundingClientRect(), k = VIEW / r.width;
    const dx = (clientX - (r.left + r.width / 2)) * k, dy = (clientY - (r.top + r.height / 2)) * k;
    if (Math.sqrt(dx * dx + dy * dy) < c.geo.rIn - 4) return -1;
    if (c.n === 1) return 0;
    let a = Math.atan2(dy, dx) + Math.PI / 2 - angleOffset;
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
  return (
    <svg
      ref={svg}
      className="gwheel"
      viewBox={`${-VIEW / 2} ${-VIEW / 2} ${VIEW} ${VIEW}`}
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
          <stop offset="0" style={{ stopColor: "var(--wheel-wedge-top)" }} />
          <stop offset="1" style={{ stopColor: "var(--wheel-wedge-bottom)" }} />
        </linearGradient>
        <radialGradient id={`${uid}l`} ref={radial} gradientUnits="userSpaceOnUse" cx="0" cy="0" r="152" />
        <mask id={`${uid}m`} maskUnits="userSpaceOnUse" x={-VIEW / 2} y={-VIEW / 2} width={VIEW} height={VIEW}>
          <path ref={rim} className="gw-rim" fillRule="evenodd" />
        </mask>
        <linearGradient id={`${uid}h`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" style={{ stopColor: "var(--wheel-hub-top)" }} />
          <stop offset="1" style={{ stopColor: "var(--wheel-hub-bottom)" }} />
        </linearGradient>
      </defs>
      <g ref={group} opacity="0">
        <g className="gw-wedges">
          {items.map((it, i) => (
            <path key={it.label} className="gw-wedge" fillRule="evenodd" style={{ fill: `url(#${uid}w)`, stroke: `url(#${uid}w)` }} d={sectorPath(-Math.PI / 2 + angleOffset + (i * TAU) / n, TAU / n, g.rIn, g.rOut, g.inset, g.gap)} />
          ))}
        </g>
        {/* The selected slice's light: drawn once, clipped to the slice by the mask. */}
        <circle r={g.rOut + 8} fill={`url(#${uid}l)`} mask={`url(#${uid}m)`} />
        <g>
          {items.map((it, i) => {
            const c = -Math.PI / 2 + angleOffset + (i * TAU) / n;
            const lx = n === 1 ? 0 : g.labelR * Math.cos(c), ly = n === 1 ? 0 : g.labelR * Math.sin(c);
            const iy = n === 1 ? 84 : ly - 9, ty = n === 1 ? 110 : ly + 12;
            return (
              <g key={it.label} role="img" aria-label={it.label}>
                <g className="gw-icon" data-i={i} transform={`translate(${(lx - 9).toFixed(2)} ${(iy - 9).toFixed(2)}) scale(0.75)`} fill="none" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" dangerouslySetInnerHTML={{ __html: GLASS_ICONS[it.icon] ?? "" }} />
                <text className="gw-label" data-i={i} x={lx.toFixed(2)} y={ty.toFixed(2)}>{it.label}</text>
              </g>
            );
          })}
        </g>
        <circle className="gw-hub" r={g.hubR} style={{ fill: `url(#${uid}h)` }} />
        <text ref={hubT} className="gw-hub-title" y="-6" />
        {hubSub && <text className="gw-hub-sub" y="14">{hubSub}</text>}
      </g>
    </svg>
  );
});
