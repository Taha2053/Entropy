import { useId, useLayoutEffect, useMemo, useRef } from "react";
import type { LucideIcon } from "lucide-react";
import { coeffs, kick, reducedMotion, register, SUBSTEP } from "@/lib/glassLoop";
import { sectorPath } from "./geometry";

export type WheelItem = { label: string; icon: LucideIcon };

const TAU = Math.PI * 2;
const METRIC_TOKENS = {
  diameter: "--wheel-diameter", inner: "--wheel-r-in", hub: "--wheel-hub-r",
  gap: "--wheel-gap", outerFillet: "--wheel-outer-fillet", innerFillet: "--wheel-inner-fillet",
  pop: "--wheel-pop", contentRadius: "--wheel-content-r", iconY: "--wheel-icon-dy",
  iconSize: "--wheel-icon-size", labelY: "--wheel-label-dy", line: "--wheel-label-line",
  accentRadius: "--wheel-accent-gradient-radius", hubRingStart: "--wl-hub-ring-start",
  iconStroke: "--wheel-icon-stroke", wrap: "--wheel-label-wrap", halo: "--wheel-halo-reach",
  response: "--wheel-response", previewWidth: "--wl-width", maxSize: "--wl-max-size",
};
type Metrics = Record<keyof typeof METRIC_TOKENS, number>;
let metrics: Metrics | undefined;

/** Static CSS geometry. The native entry warms it before the first show. */
export function wheelMetrics(): Metrics {
  if (!metrics) {
    const style = getComputedStyle(document.documentElement);
    metrics = Object.fromEntries(Object.entries(METRIC_TOKENS).map(([key, token]) =>
      [key, parseFloat(style.getPropertyValue(token))])) as Metrics;
  }
  return metrics;
}

function labelLines(label: string, max: number): string[] {
  const words = label.split(" ");
  if (label.length <= max || words.length === 1) return [label];
  let split = 1;
  while (split < words.length - 1 && words.slice(0, split + 1).join(" ").length <= label.length / 2 + 2) split++;
  return [words.slice(0, split).join(" "), words.slice(split).join(" ")];
}

export function GlassWheel({ items, selected, onSelect, label, animateOpen }: {
  items: readonly WheelItem[];
  selected: number;
  onSelect?: (index: number) => void;
  label: string;
  animateOpen?: boolean;
}) {
  const id = useId();
  const g = wheelMetrics();
  const outer = g.diameter / 2;
  const span = TAU / Math.max(1, items.length);
  const haloRadius = outer + g.halo;
  const svg = useRef<SVGSVGElement>(null);
  const groups = useRef<(SVGGElement | null)[]>([]);
  const glow = useRef<SVGGElement>(null);
  const controller = useRef<((index: number) => void) | null>(null);
  const active = useRef(selected);
  const slices = useMemo(() => items.map((item, i) => {
    // Slice zero is centred on twelve o'clock, clockwise thereafter.
    const angle = -Math.PI / 2 + i * span;
    const dx = Math.cos(angle), dy = Math.sin(angle);
    return {
      ...item, dx, dy,
      path: sectorPath(angle, span, g.inner, outer, g.gap / 2, g.outerFillet, g.innerFillet),
      lines: labelLines(item.label, g.wrap),
    };
  }), [items, g, outer, span]);

  useLayoutEffect(() => {
    const motion = slices.map((_, i) => ({ position: i === active.current ? g.pop : 0, velocity: 0 }));
    const moving = new Set<number>();
    const { k, c } = coeffs(g.response, 1);
    // One gradient layer, painted at twelve o'clock. Its spring follows the
    // selected wedge by the shortest arc, independently of logical selection.
    let angle = active.current * span, targetAngle = angle, angularVelocity = 0;
    const placeGlow = () => {
      if (glow.current) glow.current.style.transform = `rotate(${angle.toFixed(4)}rad)`;
    };
    const place = (i: number, position: number) => {
      const { dx, dy } = slices[i];
      const transform = position === 0 ? "" : `translate(${(dx * position).toFixed(3)}px, ${(dy * position).toFixed(3)}px)`;
      const group = groups.current[i];
      if (group) group.style.transform = transform;
    };
    placeGlow();
    motion.forEach(({ position }, i) => place(i, position));
    const stop = register({
      step(dt) {
        const gliding = angle !== targetAngle;
        if (moving.size === 0 && !gliding) return false;
        const reduce = reducedMotion();
        for (const i of moving) {
          const m = motion[i];
          const target = i === active.current ? g.pop : 0;
          for (let t = dt; !reduce && t > 0; ) {
            const h = Math.min(t, SUBSTEP);
            t -= h;
            m.velocity += (-k * (m.position - target) - c * m.velocity) * h;
            m.position += m.velocity * h;
          }
          if (reduce || (Math.abs(m.position - target) < 0.05 && Math.abs(m.velocity) < 3)) {
            m.position = target;
            m.velocity = 0;
            moving.delete(i);
          }
          place(i, m.position);
        }
        if (gliding) {
          const before = targetAngle - angle;
          for (let t = dt; !reduce && t > 0; ) {
            const h = Math.min(t, SUBSTEP);
            t -= h;
            angularVelocity += (k * (targetAngle - angle) - c * angularVelocity) * h;
            angle += angularVelocity * h;
          }
          const remaining = targetAngle - angle;
          if (reduce || before * remaining <= 0 || (Math.abs(remaining) < 0.003 && Math.abs(angularVelocity) < 0.5)) {
            angle = targetAngle % TAU;
            targetAngle = angle;
            angularVelocity = 0;
          }
          placeGlow();
        }
        return moving.size > 0 || angle !== targetAngle;
      },
    });
    controller.current = (index) => {
      if (index === active.current) return;
      moving.add(active.current);
      moving.add(index);
      active.current = index;
      const delta = index * span - angle;
      targetAngle = angle + Math.atan2(Math.sin(delta), Math.cos(delta));
      if ((targetAngle - angle) * angularVelocity < 0) angularVelocity = 0;
      if (reducedMotion()) {
        angle = targetAngle = index * span;
        angularVelocity = 0;
        placeGlow();
        for (const i of moving) {
          const m = motion[i];
          m.position = i === index ? g.pop : 0;
          m.velocity = 0;
          place(i, m.position);
        }
        moving.clear();
      } else {
        kick();
      }
    };
    return () => { controller.current = null; stop(); };
  }, [slices, g, span]);
  useLayoutEffect(() => {
    if (slices[selected]) controller.current?.(selected);
  }, [selected, slices]);

  return (
    <svg
      ref={svg}
      className="gwheel"
      viewBox={`${-outer} ${-outer} ${g.diameter} ${g.diameter}`}
      role="group"
      aria-label={label}
      tabIndex={onSelect ? 0 : undefined}
      onPointerMove={onSelect && ((e) => {
        const bounds = svg.current!.getBoundingClientRect();
        const dx = e.clientX - (bounds.left + bounds.width / 2);
        const dy = e.clientY - (bounds.top + bounds.height / 2);
        const radius = Math.hypot(dx, dy) * g.diameter / bounds.width;
        if (radius <= g.inner || radius > outer + g.pop) return;
        const angle = (Math.atan2(dy, dx) + Math.PI / 2 + TAU) % TAU;
        const next = Math.round(angle / TAU * slices.length) % slices.length;
        if (next !== selected) onSelect(next);
      })}
      onKeyDown={onSelect && ((e) => {
        const direction = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1
          : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
        if (direction === 0) return;
        e.preventDefault();
        onSelect((selected + direction + slices.length) % slices.length);
      })}
    >
      <defs>
        <linearGradient id={`${id}-wedge`} x2="0%" y2="100%">
          <stop offset="0" className="gw-wedge-top" />
          <stop offset="1" className="gw-wedge-bottom" />
        </linearGradient>
        <linearGradient id={`${id}-rim`} x2="0%" y2="100%">
          <stop offset="0" className="gw-rim-top" />
          <stop offset="1" className="gw-rim-bottom" />
        </linearGradient>
        <linearGradient id={`${id}-hub`} x2="0%" y2="100%">
          <stop offset="0" className="gw-hub-top" />
          <stop offset="1" className="gw-hub-bottom" />
        </linearGradient>
        <radialGradient id={`${id}-accent`} r={g.accentRadius}>
          <stop offset="0" className="gw-accent-core" />
          <stop offset="1" className="gw-accent-edge" />
        </radialGradient>
        <radialGradient id={`${id}-hub-ring`}>
          <stop offset={g.hubRingStart} className="gw-hub-ring-clear" />
          <stop offset="1" className="gw-hub-ring-shine" />
        </radialGradient>
        <radialGradient id={`${id}-shadow`}>
          <stop offset={outer / haloRadius} className="gw-shadow-edge" />
          <stop offset="1" className="gw-shadow-clear" />
        </radialGradient>
        <radialGradient id={`${id}-glow`}>
          <stop offset={items.length === 1 ? outer / haloRadius : 0} className="gw-glow-core" />
          <stop offset="1" className="gw-glow-edge" />
        </radialGradient>
      </defs>
      <g className={animateOpen ? "gw-opening" : undefined}>
        <circle cy={g.pop} r={haloRadius} fill={`url(#${id}-shadow)`} pointerEvents="none" aria-hidden="true" />
        {slices.length > 0 && (
          <g ref={glow} aria-hidden="true" className="gw-glow">
            {slices.length === 1 ? (
              <circle cy={-g.pop} r={haloRadius} fill={`url(#${id}-glow)`} />
            ) : (
              <ellipse cy={-(outer + g.inner) / 2 - g.pop}
                rx={Math.sin(span / 2) * outer + g.halo} ry={(outer - g.inner) / 2 + g.halo}
                fill={`url(#${id}-glow)`} />
            )}
          </g>
        )}
        {slices.map(({ label, icon: Icon, dx, dy, path, lines }, i) => {
          const x = dx * g.contentRadius, y = dy * g.contentRadius;
          const shift = (lines.length - 1) * g.line / 2;
          const on = selected === i;
          return (
            <g key={label} ref={(element) => { groups.current[i] = element; }} className={on ? "gw-active" : undefined}>
              <path className="gw-wedge" d={path} fill={`url(#${id}-${on ? "accent" : "wedge"})`}
                stroke={`url(#${id}-rim)`} />
              <g role="img" aria-label={label} className="gw-content">
                <Icon x={x - g.iconSize / 2} y={y + g.iconY - shift - g.iconSize / 2}
                  size={g.iconSize} strokeWidth={g.iconStroke} aria-hidden="true" />
                <text className="gw-label" x={x} y={y + g.labelY - shift}>
                  {lines.map((line, k) => <tspan key={k} x={x} dy={k === 0 ? 0 : g.line}>{line}</tspan>)}
                </text>
              </g>
            </g>
          );
        })}
        <circle r={g.inner} fill={`url(#${id}-shadow)`} pointerEvents="none" aria-hidden="true" />
        <circle className="gw-hub" r={g.hub} fill={`url(#${id}-hub)`} />
        <circle r={g.hub} fill={`url(#${id}-hub-ring)`} pointerEvents="none" />
      </g>
    </svg>
  );
}
