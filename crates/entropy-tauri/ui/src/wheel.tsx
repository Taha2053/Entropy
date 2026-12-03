import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { WheelFace, WHEEL_CATEGORIES } from "./components/wheel/WheelPreview";
import { wheelLayout } from "./components/wheel/layout";
import { api } from "./lib/api";
import { MODIFIER_LABEL } from "./lib/format";
import type { Settings } from "./lib/types";
import { useAppearance } from "./hooks/useTheme";
import { sendStandaloneInput, useStandaloneWheel } from "./hooks/useStandaloneWheel";
import type { WheelCategory, WheelPayload } from "./lib/wheelTypes";
import { hubIconFor, iconFor } from "./lib/icons-map";

const EMPTY_ITEMS: readonly { label: string }[] = [];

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

  useEffect(() => {
    let mounted = true;
    const window = getCurrentWebviewWindow();
    const show = window.listen<WheelPayload>("wheel:show", (event) => {
      setPayload(event.payload);
      setSelected(event.payload.selected);
      setShowId((id) => id + 1);
    });
    const hover = window.listen<number>("wheel:hover", (event) => {
      if (event.payload >= 0) setSelected(event.payload);
    });
    const hide = window.listen("wheel:hide", () => setPayload(null));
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
  const entries = payload?.items ?? EMPTY_ITEMS;
  const items = useMemo(() => entries.map(({ label }) => ({ label, icon: iconFor(label) })), [entries]);
  const tabs = useMemo(() => settings
    ? WHEEL_CATEGORIES.filter(({ enabled }) => settings[enabled]).map(({ id, label, icon, modifier }) => ({
        id, label, icon, badge: MODIFIER_LABEL[settings[modifier]],
      }))
    : [], [settings]);

  const anchor = payload?.anchor;
  const unit = payload?.unit;
  const category = payload?.category;
  const placement = useMemo<CSSProperties | undefined>(() => {
    if (!anchor || unit === undefined) return undefined;
    const { cx, cy } = wheelLayout(unit, tabs.length);
    return { position: "absolute", top: 0, left: 0, transform: `translate(${anchor.x - cx}px, ${anchor.y - cy}px)` };
  }, [anchor, unit, tabs.length]);

  useEffect(() => {
    const container = root.current;
    if (!placement || !container) return;

    const reportTabs = () => {
      const rects: { category: WheelCategory; x: number; y: number; width: number; height: number }[] = [];
      const buttons = container.querySelectorAll<HTMLButtonElement>(".wheel-bar [role=tab]");
      // WheelFace renders the enabled tabs in the same order as this array.
      tabs.forEach(({ id }, index) => {
        const rect = buttons.item(index)?.getBoundingClientRect();
        if (!rect) return;
        const x = Math.max(0, rect.left);
        const y = Math.max(0, rect.top);
        const width = Math.min(container.clientWidth, rect.right) - x;
        const height = Math.min(container.clientHeight, rect.bottom) - y;
        if (width > 0 && height > 0) rects.push({ category: id, x, y, width, height });
      });
      void invoke("wheel_report_tabs", { rects }).catch(console.error);
    };

    reportTabs();
    window.addEventListener("resize", reportTabs);
    return () => window.removeEventListener("resize", reportTabs);
  }, [placement, category, showId, tabs]);

  const wheel = payload && settings && (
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
  );

  return (
    <>
      {settings && <WheelAppearance settings={settings} />}
      {payload && settings && (
        <div ref={root} tabIndex={token ? -1 : undefined} className="wheel-root"
          style={{ "--wl-surface-opacity": payload.opacity } as CSSProperties}>
          {placement ? <div style={placement}>{wheel}</div> : wheel}
        </div>
      )}
    </>
  );
}
