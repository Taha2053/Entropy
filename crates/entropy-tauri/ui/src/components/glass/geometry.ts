/** Slice geometry: rounded annular segments with parallel-sided gaps. */
const TAU = Math.PI * 2;

type P = [number, number];
const at = (r: number, a: number): P => [r * Math.cos(a), r * Math.sin(a)];
const toward = (from: P, to: P, d: number): P => {
  const dx = to[0] - from[0], dy = to[1] - from[1], len = Math.hypot(dx, dy) || 1;
  return [from[0] + (dx * d) / len, from[1] + (dy * d) / len];
};
const f = (p: P) => `${p[0].toFixed(2)} ${p[1].toFixed(2)}`;

function ringPath(ri: number, ro: number) {
  return `M ${ro} 0 A ${ro} ${ro} 0 1 1 ${-ro} 0 A ${ro} ${ro} 0 1 1 ${ro} 0 Z M ${ri} 0 A ${ri} ${ri} 0 1 0 ${-ri} 0 A ${ri} ${ri} 0 1 0 ${ri} 0 Z`;
}

/**
 * Slice centred on angle `c` spanning `w`, between radii `ri` and `ro`. Neighbours keep a
 * parallel gap of `2 × gap`; the arc junctions use separate outer and inner fillets.
 */
export function sectorPath(c: number, w: number, ri: number, ro: number, gap: number, outer: number, inner: number) {
  if (w >= TAU - 0.01) return ringPath(ri, ro);
  // At both radii the endpoint is exactly `gap` units from the shared radial line.
  const o = Math.asin(gap / ro), i = Math.asin(gap / ri);
  const o0 = c - w / 2 + o, o1 = c + w / 2 - o;
  const i0 = c - w / 2 + i, i1 = c + w / 2 - i;
  const po0 = at(ro, o0), po1 = at(ro, o1), pi1 = at(ri, i1), pi0 = at(ri, i0);
  const side = Math.hypot(po0[0] - pi0[0], po0[1] - pi0[1]);
  const roFillet = Math.min(outer, side / 2, ((o1 - o0) * ro) / 2);
  const riFillet = Math.min(inner, side / 2, ((i1 - i0) * ri) / 2);
  const oa = o0 + roFillet / ro, ob = o1 - roFillet / ro;
  const ia = i1 - riFillet / ri, ib = i0 + riFillet / ri;
  const lo = ob - oa > Math.PI ? 1 : 0, li = ia - ib > Math.PI ? 1 : 0;
  return [
    `M ${f(toward(po0, pi0, roFillet))}`,
    `Q ${f(po0)} ${f(at(ro, oa))}`,
    `A ${ro} ${ro} 0 ${lo} 1 ${f(at(ro, ob))}`,
    `Q ${f(po1)} ${f(toward(po1, pi1, roFillet))}`,
    `L ${f(toward(pi1, po1, riFillet))}`,
    `Q ${f(pi1)} ${f(at(ri, ia))}`,
    `A ${ri} ${ri} 0 ${li} 0 ${f(at(ri, ib))}`,
    `Q ${f(pi0)} ${f(toward(pi0, po0, riFillet))}`,
    "Z",
  ].join(" ");
}
