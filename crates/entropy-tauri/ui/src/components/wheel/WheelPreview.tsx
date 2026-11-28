import { useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { ArrowLeftRight, Wrench, Zap } from "lucide-react";
import type { WheelCategory } from "@/lib/wheelTypes";
import type { Settings } from "@/lib/types";
import { MODIFIER_LABEL } from "@/lib/format";
import { hubIconFor, iconFor } from "@/lib/icons-map";
import { GlassWheel, wheelMetrics, type WheelItem } from "@/components/glass/GlassWheel";
import { Seg, type SegTab } from "@/components/glass/Seg";
import "@/styles/wheel.css";

export const WHEEL_CATEGORIES = [
  { id: "Conversion", label: "Convert", icon: ArrowLeftRight, badge: "Shift", enabled: "conversion_enabled", modifier: "conversion_modifier" },
  { id: "ProcessingTools", label: "Tools", icon: Wrench, badge: "Ctrl", enabled: "tools_enabled", modifier: "tools_modifier" },
  { id: "FileActions", label: "Actions", icon: Zap, badge: "Alt", enabled: "actions_enabled", modifier: "actions_modifier" },
] as const;

function wheelItems(labels: string[]): WheelItem[] {
  return labels.map((label) => ({ label, icon: iconFor(label) }));
}

const SAMPLES = {
  Conversion: wheelItems(["WebP", "JPG", "PNG", "HEIC", "TIFF", "AVIF", "BMP", "PDF"]),
  ProcessingTools: wheelItems(["Crop", "Rotate", "Edit Metadata", "Resize"]),
  FileActions: wheelItems(["Rename", "Copy", "Add to Shelf", "Share"]),
};

function FilenameChip({ name }: { name: string }) {
  const text = useRef<HTMLSpanElement>(null);
  const [truncated, setTruncated] = useState(false);

  useLayoutEffect(() => {
    const element = text.current!;
    const measure = () => setTruncated(element.scrollWidth > element.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [name]);

  return (
    <span className="wl-filename" tabIndex={truncated ? 0 : undefined}>
      <span ref={text} className="wl-filename-text">{name}</span>
      {truncated && <span className="wl-tooltip" aria-hidden="true">{name}</span>}
    </span>
  );
}

export function WheelFace({ unit, items, tabs, category, selected, name, sizeText, hubMedia,
  label, animateOpen, onSelect, onCategory, version }: {
  unit: number;
  items: readonly WheelItem[];
  tabs: readonly SegTab<WheelCategory>[];
  category: WheelCategory;
  selected: number;
  name: string;
  sizeText?: string | null;
  hubMedia?: ReactNode;
  label: string;
  animateOpen?: boolean;
  onSelect?: (index: number) => void;
  onCategory?: (category: WheelCategory) => void;
  version?: number;
}) {
  const current = items[selected];
  const HubIcon = hubIconFor(name);
  return (
    <div className="wl-design" style={{ "--wl-unit": unit } as CSSProperties}>
      {tabs.length > 0 && (
        <div className="wheel-pills">
          <Seg tabs={tabs} value={category} onChange={onCategory} label="Wheel category" className="wheel-bar" />
        </div>
      )}
      <div className="wheel-stage">
        <GlassWheel key={version ?? category} items={items} selected={selected}
          onSelect={onSelect} label={label} animateOpen={animateOpen} />
      </div>
      <div className="wl-hub" aria-hidden="true">
        {hubMedia ?? <HubIcon className="wl-hub-icon" strokeWidth={1.5} />}
        <div className="wl-hub-text"><span>{name}</span>{sizeText && <> · <span>{sizeText}</span></>}</div>
      </div>
      <div className="wl-caption">
        <span className="wl-action">{current && (category === "Conversion" ? `Convert to ${current.label}` : current.label)}</span>
        <FilenameChip name={name} />
      </div>
    </div>
  );
}

/** The production wheel face with local sample data. No native session or IPC. */
export function WheelPreview({ size, opacity = 1, category = "Conversion", interactive = true, settings }: {
  size?: number;
  opacity?: number;
  category?: WheelCategory;
  interactive?: boolean;
  settings?: Settings;
}) {
  const tabs = useMemo(() => settings
    ? WHEEL_CATEGORIES.filter(({ enabled }) => settings[enabled]).map(({ id, label, icon, modifier }) => ({
        id, label, icon, badge: MODIFIER_LABEL[settings[modifier]],
      }))
    : WHEEL_CATEGORIES, [settings]);
  const viewport = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [choice, setChoice] = useState<{ source: WheelCategory; category: WheelCategory; selected: number }>();
  const current = choice?.source === category && interactive ? choice.category : category;
  const selected = choice?.source === category && interactive ? choice.selected : 0;
  const g = wheelMetrics();
  const unit = Math.min(g.diameter / g.maxSize * width / g.previewWidth, 1) * (size ?? g.diameter) / g.diameter;
  useLayoutEffect(() => {
    const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    observer.observe(viewport.current!);
    return () => observer.disconnect();
  }, []);

  return (
    <div ref={viewport} className="wl-preview" style={{ "--wl-unit": unit, opacity } as CSSProperties}>
      {width > 0 && (
        <WheelFace unit={unit} category={current} items={SAMPLES[current]} tabs={tabs}
          selected={selected} name="photo.png" sizeText="2.4 MB" label="Wheel preview actions"
          onCategory={interactive ? (next) => setChoice({ source: category, category: next, selected: 0 }) : undefined}
          onSelect={interactive ? (index) => setChoice({ source: category, category: current, selected: index }) : undefined} />
      )}
    </div>
  );
}
