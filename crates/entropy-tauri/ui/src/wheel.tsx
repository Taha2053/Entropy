import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { Seg, type SegTab } from "./components/glass/Seg";
import { api } from "./lib/api";
import { MODIFIER_LABEL } from "./lib/format";
import type { Settings } from "./lib/types";
import { useAppearance } from "./hooks/useTheme";
import { sendStandaloneInput, useStandaloneWheel } from "./hooks/useStandaloneWheel";
import { GlassWheel, type GlassWheelHandle } from "./components/glass/GlassWheel";
import { LUCIDE } from "./components/glass/lucide";
import { hubIconFor, iconFor } from "./lib/icons-map";
import "./styles/wheel.css";

type CoreItem = {
  label: string;
  icon: string;
  description: string;
  loss: string;
  action: unknown;
};

type WheelPayload = {
  category: string;
  items: CoreItem[];
  selected: number;
  hub_title: string;
  hub_sub: string | null;
  size: number;
  /** Window pixels per design unit (see `--wl-*` in tokens.css). */
  unit: number;
  opacity: number;
  animate: boolean;
  drag: boolean;
  /** Set only for an explicitly launched wheel; echoed on every input. */
  standalone_token?: string | null;
};

type Category = "Conversion" | "ProcessingTools" | "FileActions";

const CATEGORIES = [
  { id: "Conversion", label: "Convert", icon: "arrow-left-right", enabled: "conversion_enabled", modifier: "conversion_modifier" },
  { id: "ProcessingTools", label: "Tools", icon: "wrench", enabled: "tools_enabled", modifier: "tools_modifier" },
  { id: "FileActions", label: "Actions", icon: "zap", enabled: "actions_enabled", modifier: "actions_modifier" },
] as const;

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

/** Preview of the session's first file, drawn into the hub; false keeps the file-type icon. */
function useHubThumbnail(showId: number, canvas: React.RefObject<HTMLCanvasElement | null>) {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    setShown(false);
    if (showId === 0) return;
    let live = true;
    invoke<ArrayBuffer>("wheel_thumbnail")
      .then((buffer) => {
        if (live && canvas.current) setShown(drawThumbnail(canvas.current, buffer));
      })
      .catch(() => {
        /* no preview for this file: keep the icon */
      });
    return () => {
      live = false;
    };
  }, [showId, canvas]);
  return shown;
}

function captionFor(category: string, label: string): string {
  return category === "Conversion" ? `Convert to ${label}` : label;
}

export function WheelApp() {
  const [payload, setPayload] = useState<WheelPayload | null>(null);
  const [showId, setShowId] = useState(0);
  const [selected, setSelected] = useState(0);
  const wheel = useRef<GlassWheelHandle>(null);
  const root = useRef<HTMLDivElement>(null);
  const thumb = useRef<HTMLCanvasElement>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const hasThumb = useHubThumbnail(showId, thumb);

  useEffect(() => {
    let mounted = true;
    const show = listen<WheelPayload>("wheel:show", (event) => {
      setPayload(event.payload);
      setSelected(event.payload.selected);
      setShowId((id) => id + 1);
    });
    const hover = listen<number>("wheel:hover", (event) => {
      if (event.payload >= 0) wheel.current?.select(event.payload);
    });
    const hide = listen("wheel:hide", () => setPayload(null));
    const changed = listen<Settings>("settings:changed", (event) => setSettings(event.payload));
    void Promise.all([show, hover, hide, changed])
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
      void changed.then((off) => off());
    };
  }, []);

  const token = payload?.standalone_token ?? null;
  useStandaloneWheel(token, root);

  if (!payload || !settings) return null;

  const items = payload.items.map((item) => ({
    label: item.label,
    icon: iconFor(item.label),
  }));
  const tabs: SegTab<Category>[] = CATEGORIES
    .filter((category) => settings[category.enabled])
    .map((category) => ({
      id: category.id,
      label: category.label,
      icon: category.icon,
      badge: MODIFIER_LABEL[settings[category.modifier]],
    }));
  const current = payload.items[selected];
  const hubLine = [payload.hub_title, payload.hub_sub].filter(Boolean).join(" · ");

  return (
    <div
      ref={root}
      tabIndex={token ? -1 : undefined}
      className="wheel-root"
      style={{ opacity: payload.opacity, outline: "none" }}
    >
      <WheelAppearance settings={settings} />
      <div className="wl-design" style={{ transform: `scale(${payload.unit})` }}>
        <div className="wheel-pills">
          {tabs.length > 0 && (
            <Seg
              tabs={tabs}
              value={payload.category as Category}
              onChange={(category) => {
                if (token) void sendStandaloneInput(token, { kind: "category", category });
                else void invoke("change_wheel_category", { category }).catch(console.error);
              }}
              label="Wheel category"
              className="wheel-bar"
              icons={LUCIDE}
            />
          )}
        </div>
        <div className="wheel-stage">
          {items.length > 0 && (
            <GlassWheel
              key={showId}
              ref={wheel}
              items={items}
              start={payload.selected}
              onSelect={setSelected}
              label="Entropy actions"
              animateOpen={payload.animate && settings.animations_enabled}
            />
          )}
        </div>
        <div className="wl-hub" aria-hidden="true">
          <canvas ref={thumb} className="wl-thumb" width={274} height={250} hidden={!hasThumb} />
          {!hasThumb && (
            <svg
              className="wl-hub-icon"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeLinecap="round"
              strokeLinejoin="round"
              dangerouslySetInnerHTML={{ __html: LUCIDE[hubIconFor(payload.hub_title)] }}
            />
          )}
          {hubLine && <span className="wl-hub-text">{hubLine}</span>}
        </div>
        {current && <div className="wl-caption">{captionFor(payload.category, current.label)}</div>}
      </div>
    </div>
  );
}
