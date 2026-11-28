/** Slice geometry for the wheel (design-refrence/wheel-*.png): rounded slices with parallel gaps. */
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
 * parallel gap of `2 × gap`; each corner is rounded by `corner` (quadratic fillets).
 */
export function sectorPath(c: number, w: number, ri: number, ro: number, gap: number, corner: number) {
  if (w >= TAU - 0.01) return ringPath(ri, ro);
  const o0 = c - w / 2 + gap / ro, o1 = c + w / 2 - gap / ro;
  const i0 = c - w / 2 + gap / ri, i1 = c + w / 2 - gap / ri;
  const rad = Math.max(0, Math.min(corner, (ro - ri) / 2, ((o1 - o0) * ro) / 2, ((i1 - i0) * ri) / 2));
  const po0 = at(ro, o0), po1 = at(ro, o1), pi1 = at(ri, i1), pi0 = at(ri, i0);
  const oa = o0 + rad / ro, ob = o1 - rad / ro, ia = i1 - rad / ri, ib = i0 + rad / ri;
  const lo = ob - oa > Math.PI ? 1 : 0, li = ia - ib > Math.PI ? 1 : 0;
  return [
    `M ${f(toward(po0, pi0, rad))}`,
    `Q ${f(po0)} ${f(at(ro, oa))}`,
    `A ${ro} ${ro} 0 ${lo} 1 ${f(at(ro, ob))}`,
    `Q ${f(po1)} ${f(toward(po1, pi1, rad))}`,
    `L ${f(toward(pi1, po1, rad))}`,
    `Q ${f(pi1)} ${f(at(ri, ia))}`,
    `A ${ri} ${ri} 0 ${li} 0 ${f(at(ri, ib))}`,
    `Q ${f(pi0)} ${f(toward(pi0, po0, rad))}`,
    "Z",
  ].join(" ");
}
