import { useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { ArrowLeftRight, Wrench, Zap } from "lucide-react";
import type { WheelCategory } from "@/lib/wheelTypes";
import type { Settings } from "@/lib/types";
import { MODIFIER_LABEL } from "@/lib/format";
import { hubIconFor, iconFor } from "@/lib/icons-map";
import { GlassWheel, wheelMetrics, type WheelItem } from "@/components/glass/GlassWheel";
import { Seg, type SegTab } from "@/components/glass/Seg";
import { wheelLayout, type WheelLayout } from "./layout";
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

/** Frosted file-name chip, centred under the wheel. Its width is measured so `left` is a whole px. */
function FilenameChip({ name, layout }: { name: string; layout: WheelLayout }) {
  const text = useRef<HTMLSpanElement>(null);
  const measure = useRef<HTMLSpanElement>(null);
  const [width, setWidth] = useState(layout.chipMax);
  const [truncated, setTruncated] = useState(false);
  const { chipMax, chipPad, hairline, cx } = layout;

  useLayoutEffect(() => {
    const probe = measure.current!;
    const fit = () => {
      const natural = Math.ceil(probe.getBoundingClientRect().width) + 2 * (chipPad + hairline);
      // Even widths keep the centred left edge on a whole px.
      setWidth(Math.min(chipMax, natural + (natural % 2)));
    };
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(probe);
    return () => observer.disconnect();
  }, [name, chipMax, chipPad, hairline]);

  useLayoutEffect(() => {
    const element = text.current!;
    setTruncated(element.scrollWidth > element.clientWidth);
  }, [name, width]);

  return (
    <>
      <span ref={measure} className="wl-filename-probe" aria-hidden="true">{name}</span>
      <span className="wl-filename" tabIndex={truncated ? 0 : undefined}
        style={{ left: cx - width / 2, width }}>
        <span ref={text} className="wl-filename-text">{name}</span>
        {truncated && <span className="wl-tooltip" aria-hidden="true">{name}</span>}
      </span>
    </>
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
  const HubIcon = hubIconFor(name);
  const layout = useMemo(() => wheelLayout(unit, tabs.length), [unit, tabs.length]);
  return (
    <div className="wl-design" style={layout.vars}>
      {tabs.length > 0 && (
        <div className="wheel-pills">
          <Seg tabs={tabs} value={category} onChange={onCategory} label="Wheel category" className="wheel-bar" />
        </div>
      )}
      <div className="wheel-stage">
        <GlassWheel key={version ?? category} items={items} selected={selected}
          onSelect={onSelect} label={label} animateOpen={animateOpen} size={layout.diameter} />
      </div>
      <div className="wl-hub" aria-hidden="true">
        {hubMedia ?? <HubIcon className="wl-hub-icon" strokeWidth={1.5} />}
        {sizeText && <div className="wl-hub-text">{sizeText}</div>}
      </div>
      <FilenameChip name={name} layout={layout} />
    </div>
  );
}

/** Generated stand-in for the native hub thumbnail; same canvas and class as the real wheel. */
function SampleThumbnail() {
  const canvas = useRef<HTMLCanvasElement>(null);
  useLayoutEffect(() => {
    const context = canvas.current!.getContext("2d")!;
    const { width, height } = context.canvas;
    const sky = context.createLinearGradient(0, 0, width, height);
    sky.addColorStop(0, "#7aa8ff");
    sky.addColorStop(1, "#f6b8a0");
    context.fillStyle = sky;
    context.fillRect(0, 0, width, height);
    context.fillStyle = "rgba(36, 71, 120, .85)";
    context.beginPath();
    context.moveTo(0, height);
    context.lineTo(width * .38, height * .5);
    context.lineTo(width * .6, height * .78);
    context.lineTo(width * .78, height * .58);
    context.lineTo(width, height);
    context.closePath();
    context.fill();
  }, []);
  return <canvas ref={canvas} className="wl-thumb" width={192} height={192} />;
}

/** The production wheel face with local sample data. No native session or IPC. */
export function WheelPreview({ size, opacity = 1, category = "Conversion", interactive = true, settings, fit = false, reserve }: {
  size?: number;
  opacity?: number;
  category?: WheelCategory;
  interactive?: boolean;
  settings?: Settings;
  fit?: boolean;
  /** Keep the box as tall as a wheel of this size, so resizing never moves content below it. */
  reserve?: number;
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
  // `fit`: shrink to the column width (side previews). Otherwise real pixel size: `size` is the
  // wheel diameter exactly as the native wheel draws it.
  const unit = (fit ? Math.min(g.diameter / g.maxSize * width / g.previewWidth, 1) : 1) * (size ?? g.diameter) / g.diameter;
  const frame = width > 0 ? wheelLayout(unit, tabs.length) : null;
  const height = reserve !== undefined ? wheelLayout(reserve / g.diameter, tabs.length).height : frame?.height;
  useLayoutEffect(() => {
    const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    observer.observe(viewport.current!);
    return () => observer.disconnect();
  }, []);

  return (
    <div ref={viewport} className="wl-preview"
      style={{ "--wl-surface-opacity": opacity, height } as CSSProperties}>
      {frame && (
        <div className="wl-preview-frame" style={{ width: frame.width, height: frame.height }}>
          <WheelFace unit={unit} category={current} items={SAMPLES[current]} tabs={tabs}
            selected={selected} name="photo.png" sizeText="2.4 MB" hubMedia={<SampleThumbnail />} label="Wheel preview actions"
            onCategory={interactive ? (next) => setChoice({ source: category, category: next, selected: 0 }) : undefined}
            onSelect={interactive ? (index) => setChoice({ source: category, category: current, selected: index }) : undefined} />
        </div>
      )}
    </div>
  );
}
