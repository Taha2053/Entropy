// Pure geometry for the demo wheel. No DOM, no React: everything here is
// testable with `node --test`. Units: `half` is the wheel radius in CSS px;
// the ring radii below are fractions of that radius.

export const TAU = Math.PI * 2;

/** Wedge 0 is centred on 12 o'clock; wedges run clockwise. */
export const START_ANGLE = -Math.PI / 2;

/** Hub (cancel zone) outer radius, as a fraction of the wheel radius. */
export const RING_INNER = 70 / 160;
/** Wedge outer radius, as a fraction of the wheel radius. */
export const RING_OUTER = 150 / 160;

export function wedgeMid(index: number, count: number): number {
  return START_ANGLE + index * (TAU / count);
}

/**
 * Index of the wedge under a point given relative to the wheel centre, or -1
 * when the point is in the hub (cancel zone) or outside the ring.
 */
export function indexAt(dx: number, dy: number, count: number, half: number): number {
  if (count <= 0 || half <= 0) return -1;
  const r = Math.hypot(dx, dy);
  if (r < half * RING_INNER || r > half * RING_OUTER) return -1;
  const step = TAU / count;
  const rel = (((Math.atan2(dy, dx) - START_ANGLE + step / 2) % TAU) + TAU) % TAU;
  return Math.min(count - 1, Math.floor(rel / step));
}

/**
 * Magnetic pull: move a pointer offset part of the way toward the centre line
 * of wedge `index`. `k` in [0, 1]: 0 leaves the pointer alone, 1 snaps it onto
 * the wedge's radial centre line.
 */
export function magnetPoint(
  dx: number,
  dy: number,
  index: number,
  count: number,
  k: number,
): { x: number; y: number } {
  const mid = wedgeMid(index, count);
  const ux = Math.cos(mid);
  const uy = Math.sin(mid);
  const along = dx * ux + dy * uy;
  const perpX = dx - along * ux;
  const perpY = dy - along * uy;
  return { x: dx - perpX * k, y: dy - perpY * k };
}

/**
 * Samples of an underdamped spring stepping from `from` to `to`, starting at
 * rest. Used to build WAAPI keyframes so the bloom is a real spring without a
 * per-frame JS loop. Returns `steps + 1` values; the last one is exactly `to`.
 */
export function springSamples(
  from: number,
  to: number,
  { stiffness = 420, damping = 24, durationMs = 520, steps = 40 } = {},
): number[] {
  const w0 = Math.sqrt(stiffness);
  const zeta = damping / (2 * Math.sqrt(stiffness));
  if (zeta >= 1) throw new RangeError("springSamples expects an underdamped spring");
  const wd = w0 * Math.sqrt(1 - zeta * zeta);
  const out: number[] = [];
  for (let i = 0; i <= steps; i++) {
    const t = (i / steps) * (durationMs / 1000);
    const envelope = Math.exp(-zeta * w0 * t);
    const progress = 1 - envelope * (Math.cos(wd * t) + ((zeta * w0) / wd) * Math.sin(wd * t));
    out.push(from + (to - from) * progress);
  }
  out[steps] = to;
  return out;
}
