import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type PointerEvent as ReactPointerEvent } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { GlowButton, PlainButton } from "./components/controls/Controls";
import { ChoiceField, NumberField } from "./operation-form";
import {
  ASPECTS,
  type AspectId,
  type Dims,
  type Drag,
  type Layout,
  type Rect,
  aspectRatio,
  beginDrag,
  clamp,
  clampCrop,
  cropResult,
  cursorAt,
  dragTo,
  fitAspect,
  layoutFor,
  resizeMax,
} from "./image-editor-geometry";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import rotateLeft from "../../../../data/icons/ui/rotate-left-symbolic.svg";
import rotateRight from "../../../../data/icons/wheel/rotate-symbolic.svg";
import link from "../../../../data/icons/ui/link-symbolic.svg";
import "./styles/app.css";
import "./image-editor.css";

type Mode = "crop" | "resize" | "rotate";

/** Mirrors `ImagePayload` in image_editor.rs; never contains a path. */
type Payload = {
  session: string;
  mode: Mode;
  title: string;
  width: number;
  height: number;
  preview_width: number;
  preview_height: number;
};

/** Mirrors `EditInput` in image_editor.rs. Rust validates it again against the real image. */
type EditInput =
  | { mode: "crop"; x: number; y: number; width: number; height: number }
  | { mode: "resize"; width: number; height: number }
  | { mode: "rotate"; turns: number };

const PERCENTS = [25, 50, 75] as const;
const INTEGER = /^\d+$/;

function Appearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

/** Straight-alpha RGBA from Rust -> a canvas the stage can draw (scaled, rotated) cheaply. */
function toCanvas(buffer: ArrayBuffer, width: number, height: number): HTMLCanvasElement {
  if (buffer.byteLength !== width * height * 4) throw new Error("The image preview is incomplete");
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  canvas.getContext("2d")!.putImageData(new ImageData(new Uint8ClampedArray(buffer), width, height), 0, 0);
  return canvas;
}

/** Drawing values read from the stylesheet (see image-editor.css), never hardcoded here. */
type Metrics = {
  margin: number;
  hit: number;
  handle: number;
  edgeWidth: number;
  guideWidth: number;
  dim: string;
  edge: string;
  guide: string;
  handleFill: string;
};

function readMetrics(el: Element): Metrics {
  const style = getComputedStyle(el);
  const text = (name: string) => style.getPropertyValue(name).trim();
  const px = (name: string) => parseFloat(text(name));
  return {
    margin: px("--ie-margin"),
    hit: px("--ie-hit"),
    handle: px("--ie-handle"),
    edgeWidth: px("--ie-edge-width"),
    guideWidth: px("--ie-guide-width"),
    dim: text("--ie-dim"),
    edge: text("--ie-edge"),
    guide: text("--ie-guide"),
    handleFill: text("--ie-handle-fill"),
  };
}

type Box = { w: number; h: number; dpr: number };

function paint(
  ctx: CanvasRenderingContext2D,
  bitmap: HTMLCanvasElement | null,
  dims: Dims,
  turns: number,
  crop: Rect | null,
  lay: Layout,
  m: Metrics,
) {
  const s = lay.scale;
  const odd = turns % 2 === 1;
  const dw = (odd ? dims.h : dims.w) * s;
  const dh = (odd ? dims.w : dims.h) * s;
  if (bitmap) {
    // Preview px -> canvas px: the preview may be a downscale of the true image.
    const k = (s * dims.w) / bitmap.width;
    ctx.save();
    ctx.translate(lay.ox + dw / 2, lay.oy + dh / 2);
    ctx.rotate(turns * (Math.PI / 2));
    ctx.scale(k, k);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(bitmap, -bitmap.width / 2, -bitmap.height / 2);
    ctx.restore();
  }
  if (!crop) return;

  const rx = lay.ox + crop.x * s;
  const ry = lay.oy + crop.y * s;
  const rw = crop.w * s;
  const rh = crop.h * s;
  // Dim everything outside the crop box.
  ctx.beginPath();
  ctx.rect(lay.ox, lay.oy, dw, dh);
  ctx.rect(rx, ry, rw, rh);
  ctx.fillStyle = m.dim;
  ctx.fill("evenodd");
  ctx.strokeStyle = m.edge;
  ctx.lineWidth = m.edgeWidth;
  ctx.strokeRect(rx, ry, rw, rh);
  // Rule-of-thirds guides.
  ctx.strokeStyle = m.guide;
  ctx.lineWidth = m.guideWidth;
  ctx.beginPath();
  for (const t of [1 / 3, 2 / 3]) {
    ctx.moveTo(rx + rw * t, ry);
    ctx.lineTo(rx + rw * t, ry + rh);
    ctx.moveTo(rx, ry + rh * t);
    ctx.lineTo(rx + rw, ry + rh * t);
  }
  ctx.stroke();
  // Corner and edge-midpoint handles.
  ctx.fillStyle = m.handleFill;
  const half = m.handle / 2;
  for (const [hx, hy] of [
    [rx, ry],
    [rx + rw, ry],
    [rx, ry + rh],
    [rx + rw, ry + rh],
    [rx + rw / 2, ry],
    [rx + rw / 2, ry + rh],
    [rx, ry + rh / 2],
    [rx + rw, ry + rh / 2],
  ]) {
    ctx.fillRect(hx - half, hy - half, m.handle, m.handle);
  }
}

type StageProps = {
  dims: Dims;
  bitmap: HTMLCanvasElement | null;
  turns: number;
  /** Only the Crop editor has a box to draw and drag. */
  crop: Rect | null;
  aspect: AspectId;
  onCrop: (crop: Rect) => void;
};

/** Preview canvas: draws on change only (no frame loop), plus the crop box gestures. */
function Stage({ dims, bitmap, turns, crop, aspect, onCrop }: StageProps) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const metrics = useRef<Metrics | null>(null);
  const press = useRef<{ drag: Drag; x: number; y: number } | null>(null);
  const live = useRef({ crop, aspect, box: { w: 0, h: 0, dpr: 1 } as Box });
  const [box, setBox] = useState<Box>({ w: 0, h: 0, dpr: 1 });
  live.current = { crop, aspect, box };

  useLayoutEffect(() => {
    const el = canvas.current!;
    metrics.current = readMetrics(el);
    let query: MediaQueryList | null = null;
    const measure = () => {
      const rect = el.getBoundingClientRect();
      const dpr = window.devicePixelRatio;
      setBox((prev) => (prev.w === rect.width && prev.h === rect.height && prev.dpr === dpr ? prev : { w: rect.width, h: rect.height, dpr }));
      // A DPR change (moving between monitors) does not always resize the element.
      query?.removeEventListener("change", measure);
      query = matchMedia(`(resolution: ${dpr}dppx)`);
      query.addEventListener("change", measure);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => {
      observer.disconnect();
      query?.removeEventListener("change", measure);
    };
  }, []);

  useLayoutEffect(() => {
    const el = canvas.current!;
    const m = metrics.current;
    if (!m || box.w === 0 || box.h === 0) return;
    const pixelW = Math.round(box.w * box.dpr);
    const pixelH = Math.round(box.h * box.dpr);
    if (el.width !== pixelW) el.width = pixelW;
    if (el.height !== pixelH) el.height = pixelH;
    const ctx = el.getContext("2d")!;
    ctx.setTransform(box.dpr, 0, 0, box.dpr, 0, 0);
    ctx.clearRect(0, 0, box.w, box.h);
    paint(ctx, bitmap, dims, turns, crop, layoutFor(dims, turns, box.w, box.h, m.margin), m);
  }, [box, bitmap, dims, turns, crop]);

  const point = (event: ReactPointerEvent) => {
    const rect = canvas.current!.getBoundingClientRect();
    return { x: event.clientX - rect.left, y: event.clientY - rect.top };
  };
  const layout = () => layoutFor(dims, 0, live.current.box.w, live.current.box.h, metrics.current!.margin);

  const onPointerDown = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    const { crop: current } = live.current;
    if (!current || event.button !== 0) return;
    const at = point(event);
    press.current = { drag: beginDrag(current, layout(), at.x, at.y, metrics.current!.hit), ...at };
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const onPointerMove = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    const { crop: current, aspect: ratio } = live.current;
    if (!current) return;
    const at = point(event);
    const active = press.current;
    if (active) {
      onCrop(dragTo(active.drag, current, layout(), dims, aspectRatio(ratio, dims), active, at.x, at.y));
    } else {
      event.currentTarget.style.cursor = cursorAt(current, layout(), at.x, at.y, metrics.current!.hit);
    }
  };

  const release = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    press.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  };

  return (
    <canvas
      ref={canvas}
      className="ie-canvas"
      role="img"
      aria-label="Image preview"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={release}
      onPointerCancel={release}
    />
  );
}

const ICONS = { left: rotateLeft, right: rotateRight, link } as const;

function Icon({ name }: { name: keyof typeof ICONS }) {
  return <span className="ie-glyph" style={{ maskImage: `url(${ICONS[name]})` }} aria-hidden="true" />;
}

type EditorProps = { payload: Payload; bitmap: HTMLCanvasElement | null; previewError: string | null };

function Editor({ payload, bitmap, previewError }: EditorProps) {
  const { mode, session } = payload;
  // Stable identity: the stage's draw effect depends on it.
  const dims = useMemo<Dims>(() => ({ w: payload.width, h: payload.height }), [payload.width, payload.height]);

  const [crop, setCrop] = useState<Rect>({ x: 0, y: 0, w: dims.w, h: dims.h });
  const [aspect, setAspect] = useState<AspectId>("free");
  const [size, setSize] = useState({ w: dims.w, h: dims.h });
  const [lock, setLock] = useState(true);
  // Default to one clockwise turn, the common intent.
  const [turns, setTurns] = useState(mode === "rotate" ? 1 : 0);
  // The field being typed in shows its raw text; the others show the box.
  const [editing, setEditing] = useState<{ key: string; text: string } | null>(null);
  const [error, setError] = useState<string | null>(previewError);
  const [busy, setBusy] = useState(false);
  const announced = useRef(false);

  // The decoded preview and themed form are committed. A hidden WebView may
  // not receive layout/ResizeObserver delivery until its native window maps.
  useEffect(() => {
    if (announced.current) return;
    announced.current = true;
    invoke("image_editor_ready", { session }).catch((reason) => setError(errorMessage(reason)));
  }, [session]);

  const cancel = useCallback(() => {
    invoke("image_editor_cancel", { session }).catch((reason) => setError(errorMessage(reason)));
  }, [session]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) {
        event.preventDefault();
        cancel();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [busy, cancel]);

  const shown = (key: string, value: number) => (editing?.key === key ? editing.text : String(Math.round(value)));
  const dragCrop = (next: Rect) => {
    setEditing(null);
    setCrop(next);
  };

  // Numbers -> box. Like the GTK spin buttons: clamp to the field's range, then to the image.
  const editCrop = (key: "x" | "y" | "w" | "h", text: string) => {
    setEditing({ key, text });
    if (!INTEGER.test(text.trim())) return;
    const max = { x: dims.w - 1, y: dims.h - 1, w: dims.w, h: dims.h }[key];
    const value = clamp(parseInt(text, 10), 0, max);
    const current = { x: Math.round(crop.x), y: Math.round(crop.y), w: Math.round(crop.w), h: Math.round(crop.h) };
    setCrop(clampCrop({ ...current, [key]: key === "w" || key === "h" ? Math.max(1, value) : value }, dims));
  };

  const pickAspect = (id: AspectId) => {
    setAspect(id);
    const ratio = aspectRatio(id, dims);
    if (ratio !== null) setCrop((current) => fitAspect(current, ratio, dims));
  };

  const editSize = (key: "w" | "h", text: string) => {
    setEditing({ key, text });
    if (!INTEGER.test(text.trim())) return;
    const other = key === "w" ? "h" : "w";
    const value = clamp(parseInt(text, 10), 1, resizeMax(dims[key]));
    setSize((current) => ({
      ...current,
      [key]: value,
      // The locked ratio is always the original image's.
      ...(lock && { [other]: clamp(Math.max(1, Math.round((value * dims[other]) / dims[key])), 1, resizeMax(dims[other])) }),
    }));
  };

  const scaleTo = (percent: number) => {
    setEditing(null);
    setSize({ w: Math.max(1, Math.round((dims.w * percent) / 100)), h: Math.max(1, Math.round((dims.h * percent) / 100)) });
  };

  // What Apply would send, or null while there is nothing to do (same rule as the GTK editor).
  let edit: EditInput | null = null;
  if (mode === "crop") {
    const result = cropResult(crop, dims);
    if (result) edit = { mode, ...result };
  } else if (mode === "resize") {
    if (size.w !== dims.w || size.h !== dims.h) edit = { mode, width: size.w, height: size.h };
  } else if (turns !== 0) {
    edit = { mode, turns };
  }

  const info =
    mode === "crop"
      ? `Drag to draw or move the box, drag edges to resize · original ${dims.w}×${dims.h}`
      : mode === "resize"
        ? `${dims.w}×${dims.h}  →  ${size.w}×${size.h}`
        : `Rotation: ${turns * 90}°`;

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (!edit || busy) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("image_editor_submit", { session, input: edit });
    } catch (reason) {
      setError(errorMessage(reason));
      setBusy(false);
    }
  };

  return (
    <form className="ie-form" onSubmit={submit}>
      <div className="ie-stage">
        <Stage
          dims={dims}
          bitmap={bitmap}
          turns={turns}
          crop={mode === "crop" ? crop : null}
          aspect={aspect}
          onCrop={dragCrop}
        />
      </div>
      <p className="ie-info">{info}</p>

      {mode === "crop" && (
        <div className="ie-controls" onBlur={() => setEditing(null)}>
          <NumberField id="ie-x" label="X" bounds={{ value: 0, min: 0, max: dims.w - 1 }} value={shown("x", crop.x)} onChange={(text) => editCrop("x", text)} disabled={busy} />
          <NumberField id="ie-y" label="Y" bounds={{ value: 0, min: 0, max: dims.h - 1 }} value={shown("y", crop.y)} onChange={(text) => editCrop("y", text)} disabled={busy} />
          <NumberField id="ie-w" label="Width" bounds={{ value: dims.w, min: 1, max: dims.w }} value={shown("w", crop.w)} onChange={(text) => editCrop("w", text)} disabled={busy} />
          <NumberField id="ie-h" label="Height" bounds={{ value: dims.h, min: 1, max: dims.h }} value={shown("h", crop.h)} onChange={(text) => editCrop("h", text)} disabled={busy} />
          <ChoiceField id="ie-aspect" label="Aspect ratio" choices={ASPECTS} value={aspect} onChange={pickAspect} disabled={busy} />
        </div>
      )}

      {mode === "resize" && (
        <div className="ie-controls" onBlur={() => setEditing(null)}>
          <NumberField id="ie-rw" label="Width" bounds={{ value: dims.w, min: 1, max: resizeMax(dims.w) }} value={shown("w", size.w)} onChange={(text) => editSize("w", text)} disabled={busy} />
          <button type="button" className="ie-icon" aria-pressed={lock} aria-label="Keep aspect ratio" title="Keep aspect ratio" disabled={busy} onClick={() => setLock(!lock)}>
            <Icon name="link" />
          </button>
          <NumberField id="ie-rh" label="Height" bounds={{ value: dims.h, min: 1, max: resizeMax(dims.h) }} value={shown("h", size.h)} onChange={(text) => editSize("h", text)} disabled={busy} />
          {PERCENTS.map((percent) => (
            <button key={percent} type="button" className="ie-chip" disabled={busy} onClick={() => scaleTo(percent)}>
              {percent}%
            </button>
          ))}
        </div>
      )}

      {mode === "rotate" && (
        <div className="ie-controls ie-turns">
          <button type="button" className="ie-icon" aria-label="Rotate left" title="Rotate left" disabled={busy} onClick={() => setTurns((turns + 3) % 4)}>
            <Icon name="left" />
          </button>
          <button type="button" className="ie-icon" aria-label="Rotate right" title="Rotate right" disabled={busy} onClick={() => setTurns((turns + 1) % 4)}>
            <Icon name="right" />
          </button>
        </div>
      )}

      {error && (
        <p className="ie-error" role="alert">
          {error}
        </p>
      )}
      <div className="ie-actions">
        <PlainButton onClick={cancel} disabled={busy}>
          Cancel
        </PlainButton>
        <GlowButton type="submit" disabled={!edit || !bitmap || busy}>
          Apply
        </GlowButton>
      </div>
    </form>
  );
}

function ImageEditorApp() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [loaded, setLoaded] = useState<EditorProps | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let mounted = true;
    // Register the live listener before the first read so no change is lost.
    const changed = listen<Settings>("settings:changed", (event) => setSettings(event.payload));
    void changed
      .then(() => Promise.all([api.getSettings(), invoke<Payload>("image_editor_payload")]))
      .then(async ([saved, payload]) => {
        let bitmap: HTMLCanvasElement | null = null;
        let previewError: string | null = null;
        try {
          const pixels = await invoke<ArrayBuffer>("image_editor_preview", { session: payload.session });
          bitmap = toCanvas(pixels, payload.preview_width, payload.preview_height);
        } catch (reason) {
          previewError = errorMessage(reason);
        }
        if (!mounted) return;
        setSettings((current) => current ?? saved);
        setLoaded({ payload, bitmap, previewError });
      })
      .catch((reason) => mounted && setError(errorMessage(reason)));
    return () => {
      mounted = false;
      void changed.then((off) => off());
    };
  }, []);

  return (
    <>
      {settings && <Appearance settings={settings} />}
      {loaded && settings ? (
        <Editor {...loaded} />
      ) : (
        error && (
          <div className="ie-form">
            <p className="ie-error" role="alert">
              {error}
            </p>
          </div>
        )
      )}
    </>
  );
}

createRoot(document.getElementById("root")!).render(<ImageEditorApp />);
