import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type PointerEvent as ReactPointerEvent } from "react";
import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Crop, Image, Link, Maximize2, RotateCcw, RotateCw, Unlink } from "lucide-react";
import { Button, IconButton, PageScroll, Segmented, SettingsGroup, SettingsRow, TitleBar, WindowFrame } from "@/components/ui";
import { ChoiceField, ToolNumberField, wholeNumberError } from "./operation-form";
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
import "./styles/app.css";
import "./styles/operation.css";
import "./styles/image-editor.css";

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

const SCALES = [25, 50, 75].map((value) => ({ value, label: `${value}%` }));
const MODE_ICONS = { crop: Crop, resize: Maximize2, rotate: RotateCw } as const;

function Appearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

function editorError(reason: unknown, fallback: string) {
  console.error(reason);
  const message = errorMessage(reason);
  if (message.includes("image changed or is no longer readable")) return "The image changed or could not be read. Select it again.";
  if (message.includes("editor is no longer active") || message.includes("No image editor is active")) return "This editor has closed. Open it again to make changes.";
  if (message.includes("crop box must stay inside")) return "Keep the crop area inside the image.";
  if (message.includes("crop box covers the whole image")) return "Choose a smaller crop area.";
  if (message.includes("size is unchanged")) return "Set a different width or height to resize the image.";
  return fallback;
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
  handleWidth: number;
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
    handleWidth: px("--ie-handle-width"),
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
  // Draw corner brackets only; the existing edge-midpoint hit targets still work.
  const arm = Math.min(m.handle, rw / 3, rh / 3);
  ctx.save();
  ctx.strokeStyle = m.handleFill;
  ctx.lineWidth = m.handleWidth;
  ctx.lineJoin = "round";
  ctx.lineCap = "round";
  ctx.beginPath();
  for (const [hx, hy, dx, dy] of [
    [rx, ry, 1, 1],
    [rx + rw, ry, -1, 1],
    [rx, ry + rh, 1, -1],
    [rx + rw, ry + rh, -1, -1],
  ]) {
    ctx.moveTo(hx + dx * arm, hy);
    ctx.lineTo(hx, hy);
    ctx.lineTo(hx, hy + dy * arm);
  }
  ctx.stroke();
  ctx.restore();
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
  const [editing, setEditing] = useState<{ key: keyof Rect; text: string } | null>(null);
  const [error, setError] = useState<string | null>(previewError);
  const [busy, setBusy] = useState(false);
  const announced = useRef(false);

  // The decoded preview and themed form are committed. A hidden WebView may
  // not receive layout/ResizeObserver delivery until its native window maps.
  useEffect(() => {
    if (announced.current) return;
    announced.current = true;
    invoke("image_editor_ready", { session }).catch((reason) => setError(editorError(reason, "Couldn’t show the image editor.")));
  }, [session]);

  const cancel = useCallback(() => {
    invoke("image_editor_cancel", { session }).catch((reason) => setError(editorError(reason, "Couldn’t cancel the edit.")));
  }, [session]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented && !busy) {
        event.preventDefault();
        cancel();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [busy, cancel]);

  const min = (key: keyof Rect) => key === "w" || key === "h" ? 1 : 0;
  const max = (key: keyof Rect) => {
    if (key === "x") return dims.w - 1;
    if (key === "y") return dims.h - 1;
    return mode === "resize" ? resizeMax(dims[key]) : dims[key];
  };
  const invalidEdit = editing && wholeNumberError(editing.text, min(editing.key), max(editing.key));
  const dragCrop = (next: Rect) => {
    setEditing(null);
    setCrop(next);
  };

  // Valid edits update the box live; its combined bounds still clamp to the image.
  const editCrop = (key: keyof Rect, text: string) => {
    setEditing({ key, text });
    if (wholeNumberError(text, min(key), max(key))) return;
    const current = { x: Math.round(crop.x), y: Math.round(crop.y), w: Math.round(crop.w), h: Math.round(crop.h) };
    setCrop(clampCrop({ ...current, [key]: Number(text) }, dims));
  };

  const pickAspect = (id: AspectId) => {
    setAspect(id);
    const ratio = aspectRatio(id, dims);
    if (ratio !== null) setCrop((current) => fitAspect(current, ratio, dims));
  };

  const editSize = (key: "w" | "h", text: string) => {
    setEditing({ key, text });
    if (wholeNumberError(text, min(key), max(key))) return;
    const other = key === "w" ? "h" : "w";
    const value = Number(text);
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

  const field = (key: keyof Rect, label: string) => {
    const value = Math.round(mode === "crop" || key === "x" || key === "y" ? crop[key] : size[key]);
    const active = editing?.key === key;
    return <ToolNumberField id={`ie-${key}`} label={label} unit="px" bounds={{ value, min: min(key), max: max(key) }}
      value={active ? editing.text : String(value)} error={active ? invalidEdit || undefined : undefined}
      onChange={(text) => {
        if (mode === "crop") editCrop(key, text);
        else if (key === "w" || key === "h") editSize(key, text);
      }} disabled={busy} />;
  };
  const scale = mode === "resize" ? SCALES.find(({ value }) =>
    size.w === Math.max(1, Math.round((dims.w * value) / 100)) && size.h === Math.max(1, Math.round((dims.h * value) / 100)))?.value ?? 0 : 0;
  const info = mode === "crop" ? `Original: ${dims.w}×${dims.h} px · Drag to draw, move or resize the crop area.`
    : mode === "resize" ? `${dims.w}×${dims.h} → ${size.w}×${size.h} px` : null;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!edit || !bitmap || invalidEdit || busy) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("image_editor_submit", { session, input: edit });
    } catch (reason) {
      setError(editorError(reason, "Couldn’t apply the edit. Try again."));
      setBusy(false);
    }
  };

  return (
    <form className="tool-form" onSubmit={submit}>
      <PageScroll className="tool-body">
        <div className="ie-workspace">
          <figure className="ie-preview">
            <div className="ie-stage">
              <Stage dims={dims} bitmap={bitmap} turns={turns} crop={mode === "crop" ? crop : null} aspect={aspect} onCrop={dragCrop} />
            </div>
            {info && <figcaption className="tool-note">{info}</figcaption>}
          </figure>
          <div className="ie-panel" onBlur={() => { if (!invalidEdit) setEditing(null); }}>
            {mode === "crop" && (
              <SettingsGroup title="Crop area">
                <ChoiceField id="ie-aspect" label="Aspect ratio" choices={ASPECTS} value={aspect} onChange={pickAspect} disabled={busy} />
                {field("x", "X")}
                {field("y", "Y")}
                {field("w", "Width")}
                {field("h", "Height")}
              </SettingsGroup>
            )}
            {mode === "resize" && (
              <>
                <SettingsGroup title="Dimensions">
                  {field("w", "Width")}
                  {field("h", "Height")}
                  <SettingsRow label="Keep aspect ratio" control={
                    <IconButton variant="secondary" label="Keep aspect ratio" aria-pressed={lock} disabled={busy}
                      icon={lock ? <Link strokeWidth={1.5} /> : <Unlink strokeWidth={1.5} />} onClick={() => setLock(!lock)} />
                  } />
                </SettingsGroup>
                <Segmented aria-label="Scale from original dimensions" options={SCALES} value={scale} onChange={scaleTo} disabled={busy} />
              </>
            )}
            {mode === "rotate" && (
              <SettingsGroup title="Rotation" className="ie-rotation">
                <div className="ie-turns">
                  <IconButton variant="secondary" label="Rotate left" icon={<RotateCcw strokeWidth={1.5} />}
                    disabled={busy} onClick={() => setTurns((turns + 3) % 4)} />
                  <output className="ie-degrees" aria-label="Rotation angle">{turns * 90}°</output>
                  <IconButton variant="secondary" label="Rotate right" icon={<RotateCw strokeWidth={1.5} />}
                    disabled={busy} onClick={() => setTurns((turns + 1) % 4)} />
                </div>
              </SettingsGroup>
            )}
          </div>
        </div>
      </PageScroll>
      <footer className="tool-footer">
        {error && <p className="ctl-error tool-error" role="alert">{error}</p>}
        <div className="tool-actions">
          <Button onClick={cancel} disabled={busy}>Cancel</Button>
          <Button variant="primary" type="submit" disabled={!edit || !bitmap || Boolean(invalidEdit) || busy}>
            {mode === "crop" ? "Crop" : mode === "resize" ? "Resize" : "Rotate"}
          </Button>
        </div>
      </footer>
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
          previewError = editorError(reason, "Couldn’t load the image preview. Open the image again to retry.");
        }
        if (!mounted) return;
        setSettings((current) => current ?? saved);
        setLoaded({ payload, bitmap, previewError });
      })
      .catch((reason) => mounted && setError(editorError(reason, "Couldn’t load the image editor.")));
    return () => {
      mounted = false;
      void changed.then((off) => off(), () => {});
    };
  }, []);
  const ToolIcon = loaded ? MODE_ICONS[loaded.payload.mode] : Image;

  return (
    <WindowFrame>
      {settings && <Appearance settings={settings} />}
      <TitleBar title={loaded?.payload.title ?? "Edit Image"} icon={<ToolIcon strokeWidth={1.5} />} maximizable={false} minimizable={false} />
      {loaded && settings ? <Editor {...loaded} /> : (
        <PageScroll className="tool-body">
          {error ? <p className="ctl-error" role="alert">{error}</p> : <p className="tool-note" role="status">Loading image…</p>}
        </PageScroll>
      )}
    </WindowFrame>
  );
}

installChromeGuards();
createRoot(document.getElementById("root")!).render(<ImageEditorApp />);
