/**
 * Pure geometry for the image editor: the retained GTK editor's math (layout, crop clamping, aspect
 * fitting, drag modes) ported one to one. All coordinates are CSS pixels in the canvas, or true
 * (EXIF-oriented) image pixels for crops and sizes.
 */

export type Dims = { w: number; h: number };
export type Rect = { x: number; y: number; w: number; h: number };
/** Image -> canvas transform: the displayed image's top-left corner and scale. */
export type Layout = { ox: number; oy: number; scale: number };

export type AspectId = "free" | "square" | "4:3" | "3:2" | "16:9" | "original";
export const ASPECTS: readonly { id: AspectId; label: string }[] = [
  { id: "free", label: "Free" },
  { id: "square", label: "Square" },
  { id: "4:3", label: "4:3" },
  { id: "3:2", label: "3:2" },
  { id: "16:9", label: "16:9" },
  { id: "original", label: "Original" },
];

export const clamp = (value: number, lo: number, hi: number) => (value < lo ? lo : value > hi ? hi : value);

/** Width / height for a ratio choice, or null for a free box. */
export function aspectRatio(id: AspectId, dims: Dims): number | null {
  switch (id) {
    case "square":
      return 1;
    case "4:3":
      return 4 / 3;
    case "3:2":
      return 3 / 2;
    case "16:9":
      return 16 / 9;
    case "original":
      return dims.w / dims.h;
    default:
      return null;
  }
}

/** Displayed image size after `turns` quarter turns and the image -> canvas transform that centres it. */
export function layoutFor(dims: Dims, turns: number, aw: number, ah: number, margin: number): Layout {
  const odd = turns % 2 === 1;
  const w = odd ? dims.h : dims.w;
  const h = odd ? dims.w : dims.h;
  const scale = Math.max(0.01, Math.min((aw - 2 * margin) / w, (ah - 2 * margin) / h));
  return { ox: (aw - w * scale) / 2, oy: (ah - h * scale) / 2, scale };
}

/** Keep a crop box at least 1 px and inside the image. */
export function clampCrop({ x, y, w, h }: Rect, dims: Dims): Rect {
  const cw = clamp(w, 1, dims.w);
  const ch = clamp(h, 1, dims.h);
  return { x: clamp(x, 0, dims.w - cw), y: clamp(y, 0, dims.h - ch), w: cw, h: ch };
}

/** Largest centred box of ratio `a` inside the current one. */
export function fitAspect({ x, y, w, h }: Rect, a: number, dims: Dims): Rect {
  const [nw, nh] = w / h > a ? [h * a, h] : [w, w / a];
  return clampCrop({ x: x + (w - nw) / 2, y: y + (h - nh) / 2, w: nw, h: nh }, dims);
}

export type Drag =
  | { kind: "new"; ax: number; ay: number }
  | { kind: "move"; origin: Rect }
  /** Edges being dragged. */
  | { kind: "resize"; l: boolean; t: boolean; r: boolean; b: boolean };

/** Which edges the pointer is within `hit` px of (or `null` for none), as in the GTK drag-begin. */
function edgesAt(crop: Rect, lay: Layout, wx: number, wy: number, hit: number) {
  const rx = lay.ox + crop.x * lay.scale;
  const ry = lay.oy + crop.y * lay.scale;
  const rw = crop.w * lay.scale;
  const rh = crop.h * lay.scale;
  const near = (a: number, b: number) => Math.abs(a - b) <= hit;
  const insideY = wy >= ry - hit && wy <= ry + rh + hit;
  const insideX = wx >= rx - hit && wx <= rx + rw + hit;
  const l = near(wx, rx) && insideY;
  const t = near(wy, ry) && insideX;
  const r = near(wx, rx + rw) && insideY;
  const b = near(wy, ry + rh) && insideX;
  const inside = wx > rx && wx < rx + rw && wy > ry && wy < ry + rh;
  return { l, t, r, b, inside };
}

/** The gesture a press at (wx, wy) starts: resize an edge, move the box, or draw a new one. */
export function beginDrag(crop: Rect, lay: Layout, wx: number, wy: number, hit: number): Drag {
  const { l, t, r, b, inside } = edgesAt(crop, lay, wx, wy, hit);
  if (l || t || r || b) return { kind: "resize", l, t, r, b };
  if (inside) return { kind: "move", origin: crop };
  return { kind: "new", ax: (wx - lay.ox) / lay.scale, ay: (wy - lay.oy) / lay.scale };
}

/** CSS cursor for a hover at (wx, wy). */
export function cursorAt(crop: Rect, lay: Layout, wx: number, wy: number, hit: number): string {
  const { l, t, r, b, inside } = edgesAt(crop, lay, wx, wy, hit);
  if ((l && t) || (r && b)) return "nwse-resize";
  if ((r && t) || (l && b)) return "nesw-resize";
  if (l || r) return "ew-resize";
  if (t || b) return "ns-resize";
  return inside ? "move" : "crosshair";
}

/**
 * The crop box after the pointer moved to (wx, wy). `start` is where the press happened (canvas px);
 * `crop` is the box before this update. With a locked ratio the height follows the width unless the
 * box is being moved.
 */
export function dragTo(
  drag: Drag,
  crop: Rect,
  lay: Layout,
  dims: Dims,
  aspect: number | null,
  start: { x: number; y: number },
  wx: number,
  wy: number,
): Rect {
  const s = lay.scale;
  const px = clamp((wx - lay.ox) / s, 0, dims.w);
  const py = clamp((wy - lay.oy) / s, 0, dims.h);
  let next: Rect;
  switch (drag.kind) {
    case "new":
      next = { x: Math.min(drag.ax, px), y: Math.min(drag.ay, py), w: Math.abs(px - drag.ax), h: Math.abs(py - drag.ay) };
      break;
    case "move":
      next = { ...drag.origin, x: drag.origin.x + (wx - start.x) / s, y: drag.origin.y + (wy - start.y) / s };
      break;
    case "resize": {
      let x0 = crop.x;
      let y0 = crop.y;
      let x1 = crop.x + crop.w;
      let y1 = crop.y + crop.h;
      if (drag.l) x0 = Math.min(px, x1 - 1);
      if (drag.r) x1 = Math.max(px, x0 + 1);
      if (drag.t) y0 = Math.min(py, y1 - 1);
      if (drag.b) y1 = Math.max(py, y0 + 1);
      next = { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
      break;
    }
  }
  if (aspect !== null && drag.kind !== "move") next = { ...next, h: next.w / aspect };
  return clampCrop(next, dims);
}

export type CropEdit = { x: number; y: number; width: number; height: number };

/** The crop to apply, or null while the box still covers the whole image (nothing to do). */
export function cropResult(crop: Rect, dims: Dims): CropEdit | null {
  const x = Math.round(crop.x);
  const y = Math.round(crop.y);
  const width = Math.max(1, Math.min(Math.round(crop.w), dims.w - x));
  const height = Math.max(1, Math.min(Math.round(crop.h), dims.h - y));
  return width < dims.w || height < dims.h ? { x, y, width, height } : null;
}

/** Resize ceiling: four times the original edge, like the GTK spin buttons. */
export const resizeMax = (edge: number) => edge * 4;
