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
import { iconFor } from "./lib/icons-map";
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
  opacity: number;
  animate: boolean;
  drag: boolean;
  /** Set only for an explicitly launched wheel; echoed on every input. */
  standalone_token?: string | null;
};

type Category = "Conversion" | "ProcessingTools" | "FileActions";

const CATEGORIES = [
  { id: "Conversion", label: "Convert", enabled: "conversion_enabled", modifier: "conversion_modifier" },
  { id: "ProcessingTools", label: "Tools", enabled: "tools_enabled", modifier: "tools_modifier" },
  { id: "FileActions", label: "Actions", enabled: "actions_enabled", modifier: "actions_modifier" },
] as const;

function WheelAppearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

/** Viewbox radius ratio of the glass wheel (see GlassWheel geometry). */
const RATIO = 0.74;
/** Website viewBox is 340 wide with a 152 outer radius. */
const VIEW_SCALE = 340 / 304;

function truncate(name: string, max = 18): string {
  return name.length > max ? `${name.slice(0, max - 1)}…` : name;
}

export function WheelApp() {
  const [payload, setPayload] = useState<WheelPayload | null>(null);
  const [showId, setShowId] = useState(0);
  const wheel = useRef<GlassWheelHandle>(null);
  const root = useRef<HTMLDivElement>(null);
  const [settings, setSettings] = useState<Settings | null>(null);

  useEffect(() => {
    let mounted = true;
    const show = listen<WheelPayload>("wheel:show", (event) => {
      setPayload(event.payload);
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

  const size = payload.size;
  const svg = size * RATIO * VIEW_SCALE;
  const items = payload.items.map((item) => ({
    label: item.label,
    icon: iconFor(item.icon),
  }));
  const tabs: SegTab<Category>[] = CATEGORIES
    .filter((category) => settings[category.enabled])
    .map((category) => ({
      id: category.id,
      label: category.label,
      badge: MODIFIER_LABEL[settings[category.modifier]],
    }));

  return (
    <div
      ref={root}
      tabIndex={token ? -1 : undefined}
      className="wheel-root"
      style={{ width: size, height: size + 96, opacity: payload.opacity, outline: "none" }}
    >
      <WheelAppearance settings={settings} />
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
          small
        />
        )}
      </div>
      <div
        className="wheel-stage"
        style={{
          left: (size - svg) / 2,
          top: 62 + (size - svg) / 2,
          width: svg,
          height: svg,
        }}
      >
        {items.length > 0 && (
          <GlassWheel
            key={showId}
            ref={wheel}
            items={items}
            start={payload.selected}
            angleOffset={Math.PI / items.length}
            hubSub={payload.hub_sub ?? undefined}
            label="Entropy actions"
            animateOpen={payload.animate && settings.animations_enabled}
          />
        )}
      </div>
      {payload.hub_title && (
        <span className="wheel-badge">{truncate(payload.hub_title)}</span>
      )}
    </div>
  );
}
