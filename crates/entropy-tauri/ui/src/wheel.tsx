import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { WheelFace, WHEEL_CATEGORIES } from "./components/wheel/WheelPreview";
import { wheelMetrics } from "./components/glass/GlassWheel";
import { api } from "./lib/api";
import { MODIFIER_LABEL } from "./lib/format";
import type { Settings } from "./lib/types";
import { useAppearance } from "./hooks/useTheme";
import { sendStandaloneInput, useStandaloneWheel } from "./hooks/useStandaloneWheel";
import type { WheelCategory } from "./lib/wheelTypes";
import { hubIconFor, iconFor } from "./lib/icons-map";

const EMPTY_ITEMS: readonly { label: string }[] = [];
type WheelPayload = {
  category: WheelCategory;
  items: { label: string }[];
  selected: number;
  hub_title: string;
  hub_sub: string | null;
  /** Size setting divided by the 300 px design diameter; native layout handles display scaling. */
  unit: number;
  opacity: number;
  animate: boolean;
  /** Set only for an explicitly launched wheel; echoed on every input. */
  standalone_token?: string | null;
  /** Compositor blur is available behind the wheel; `wheel:blur` carries the same flag. */
  blur?: boolean;
};

type BlurShape =
  | { kind: "circle"; cx: number; cy: number; r: number }
  | { kind: "rrect"; x: number; y: number; w: number; h: number; radius: number };

function WheelAppearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

/** Native layout: `width: u32 LE, height: u32 LE, RGBA bytes`. */
function drawThumbnail(canvas: HTMLCanvasElement, buffer: ArrayBuffer): boolean {
  if (buffer.byteLength < 8) return false;
  const view = new DataView(buffer);
  const width = view.getUint32(0, true);
  const height = view.getUint32(4, true);
  if (width === 0 || height === 0 || buffer.byteLength !== 8 + width * height * 4) return false;
  const source = document.createElement("canvas");
  source.width = width;
  source.height = height;
  source.getContext("2d")!.putImageData(new ImageData(new Uint8ClampedArray(buffer, 8), width, height), 0, 0);
  // Cover-crop into the thumbnail frame.
  const scale = Math.max(canvas.width / width, canvas.height / height);
  const sw = canvas.width / scale, sh = canvas.height / scale;
  const context = canvas.getContext("2d")!;
  context.clearRect(0, 0, canvas.width, canvas.height);
  context.drawImage(source, (width - sw) / 2, (height - sh) / 2, sw, sh, 0, 0, canvas.width, canvas.height);
  return true;
}

/** The native window is shown before its payload is emitted; decode once per open. */
function HubThumbnail({ name }: { name: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [shown, setShown] = useState(false);
  const Icon = hubIconFor(name);
  useEffect(() => {
    let live = true;
    void invoke<ArrayBuffer>("wheel_thumbnail")
      .then((buffer) => {
        if (live && canvas.current) setShown(drawThumbnail(canvas.current, buffer));
      })
      .catch(() => {
        // Files without a preview keep their file-type icon.
      });
    return () => { live = false; };
  }, []);
  return (
    <>
      <canvas ref={canvas} className="wl-thumb" width={192} height={192} hidden={!shown} />
      {!shown && <Icon className="wl-hub-icon" strokeWidth={1.5} />}
    </>
  );
}

export function WheelApp() {
  const [payload, setPayload] = useState<WheelPayload | null>(null);
  const [showId, setShowId] = useState(0);
  const [selected, setSelected] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [blur, setBlur] = useState(false);

  useEffect(() => {
    let mounted = true;
    const show = listen<WheelPayload>("wheel:show", (event) => {
      setPayload(event.payload);
      if (typeof event.payload.blur === "boolean") setBlur(event.payload.blur);
      setSelected(event.payload.selected);
      setShowId((id) => id + 1);
    });
    const hover = listen<number>("wheel:hover", (event) => {
      if (event.payload >= 0) setSelected(event.payload);
    });
    const hide = listen("wheel:hide", () => setPayload(null));
    const blurState = listen<{ available: boolean }>("wheel:blur", (event) => setBlur(event.payload.available));
    const changed = listen<Settings>("settings:changed", (event) => setSettings(event.payload));
    void Promise.all([show, hover, hide, blurState, changed])
      .then(() => api.getSettings())
      .then(async (saved) => {
        if (!mounted) return;
        setSettings(saved);
        await invoke("wheel_ready");
      })
      .catch(console.error);
    return () => {
      mounted = false;
      void show.then((off) => off());
      void hover.then((off) => off());
      void hide.then((off) => off());
      void blurState.then((off) => off());
      void changed.then((off) => off());
    };
  }, []);

  const token = payload?.standalone_token ?? null;
  useStandaloneWheel(token, root);
  const entries = payload?.items ?? EMPTY_ITEMS;
  const items = useMemo(() => entries.map(({ label }) => ({ label, icon: iconFor(label) })), [entries]);
  const tabs = useMemo(() => settings
    ? WHEEL_CATEGORIES.filter(({ enabled }) => settings[enabled]).map(({ id, label, icon, modifier }) => ({
        id, label, icon, badge: MODIFIER_LABEL[settings[modifier]],
      }))
    : [], [settings]);

  const mounted = payload !== null && settings !== null;
  const unit = payload?.unit;
  const category = payload?.category;
  const title = payload?.hub_title;
  // Tell the native side where the frosted surfaces are, once layout is final, for compositor blur.
  useEffect(() => {
    const container = root.current;
    if (!mounted || !container) return;
    const design = container.querySelector<HTMLElement>(".wl-design");
    if (!design) return;
    let frame = 0;
    const report = () => {
      frame = 0;
      const origin = design.getBoundingClientRect();
      const shapes: BlurShape[] = [];
      const disc = design.querySelector<SVGSVGElement>(".gwheel")?.getBoundingClientRect();
      if (disc) {
        // The popped wedge reaches `pop` design units past the outer radius.
        const g = wheelMetrics();
        shapes.push({
          kind: "circle",
          cx: Math.round(disc.left - origin.left + disc.width / 2),
          cy: Math.round(disc.top - origin.top + disc.height / 2),
          r: Math.round((g.diameter / 2 + g.pop) * disc.width / g.diameter),
        });
      }
      for (const element of design.querySelectorAll<HTMLElement>(".wheel-bar, .wl-filename")) {
        const box = element.getBoundingClientRect();
        shapes.push({
          kind: "rrect",
          x: Math.round(box.left - origin.left), y: Math.round(box.top - origin.top),
          w: Math.round(box.width), h: Math.round(box.height),
          radius: Math.round(box.height / 2),
        });
      }
      void invoke("wheel_blur_shapes", { shapes }).catch(console.error);
    };
    const schedule = () => { if (!frame) frame = requestAnimationFrame(report); };
    schedule();
    const observer = new ResizeObserver(schedule);
    observer.observe(design);
    for (const element of design.querySelectorAll(".wheel-bar, .wl-filename")) observer.observe(element);
    return () => {
      observer.disconnect();
      if (frame) cancelAnimationFrame(frame);
    };
  }, [mounted, showId, unit, category, title, tabs]);

  return (
    <>
      {settings && <WheelAppearance settings={settings} />}
      {payload && settings && (
        <div ref={root} tabIndex={token ? -1 : undefined} className="wheel-root" data-blur={blur ? "on" : "off"}
          style={{ "--wl-surface-opacity": payload.opacity } as CSSProperties}>
          <WheelFace
            unit={payload.unit}
            items={items}
            tabs={tabs}
            category={payload.category}
            selected={selected}
            name={payload.hub_title}
            sizeText={payload.hub_sub}
            hubMedia={<HubThumbnail key={payload.hub_title} name={payload.hub_title} />}
            label="Entropy actions"
            version={showId}
            animateOpen={payload.animate && settings.animations_enabled}
            onCategory={(category) => {
              if (token) void sendStandaloneInput(token, { kind: "category", category });
              else void invoke("change_wheel_category", { category }).catch(console.error);
            }}
          />
        </div>
      )}
    </>
  );
}
