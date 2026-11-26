/** Slice geometry from the Glass Selector Lab (ENTROPY_GLASS_SPEC.md 4.4), verbatim. */
const TAU = Math.PI * 2;

function pt2(r: number, a: number) {
  return (r * Math.cos(a)).toFixed(2) + " " + (r * Math.sin(a)).toFixed(2);
}
function ringPath(ri: number, ro: number) {
  return `M ${ro} 0 A ${ro} ${ro} 0 1 1 ${-ro} 0 A ${ro} ${ro} 0 1 1 ${ro} 0 Z M ${ri} 0 A ${ri} ${ri} 0 1 0 ${-ri} 0 A ${ri} ${ri} 0 1 0 ${ri} 0 Z`;
}
/** The lab's sectorPath(): `inset` and `gap` are the 4 and 5 of the spec. */
export function sectorPath(c: number, w: number, r0: number, r1: number, inset = 4, gap = 5) {
  const ro = r1 - inset, ri = r0 + inset;
  if (w >= TAU - 0.01) return ringPath(ri, ro);
  const ao = gap / ro, ai = gap / ri;
  const o0 = c - w / 2 + ao, o1 = c + w / 2 - ao, i0 = c - w / 2 + ai, i1 = c + w / 2 - ai;
  const lo = o1 - o0 > Math.PI ? 1 : 0, li = i1 - i0 > Math.PI ? 1 : 0;
  return `M ${pt2(ro, o0)} A ${ro} ${ro} 0 ${lo} 1 ${pt2(ro, o1)} L ${pt2(ri, i1)} A ${ri} ${ri} 0 ${li} 0 ${pt2(ri, i0)} Z`;
}

