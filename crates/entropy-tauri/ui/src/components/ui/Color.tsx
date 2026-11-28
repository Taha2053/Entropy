import { useId, useRef, useState, type CSSProperties, type PointerEvent, type ReactNode } from "react";
import { clamp } from "@/lib/glassLoop";
import { TextField } from "./Fields";
import { Popover } from "./Overlays";
import { Tooltip } from "./Tooltip";
import { Slider } from "./Slider";

const presets = [
  ["Blue", "--preset-blue"], ["Purple", "--preset-purple"], ["Pink", "--preset-pink"], ["Red", "--preset-red"],
  ["Orange", "--preset-orange"], ["Yellow", "--preset-yellow"], ["Green", "--preset-green"], ["Teal", "--preset-teal"],
  ["Cyan", "--preset-cyan"], ["Graphite", "--preset-graphite"],
] as const;

const hexValue = /^#?([a-f0-9]{6})$/i;
interface Hsv { h: number; s: number; v: number }

function hsvFromHex(hex: string): Hsv {
  const rgb = Number.parseInt(hexValue.exec(hex)?.[1] ?? "000000", 16);
  const r = (rgb >> 16) / 255, g = (rgb >> 8 & 255) / 255, b = (rgb & 255) / 255;
  const max = Math.max(r, g, b), diff = max - Math.min(r, g, b);
  const h = diff === 0 ? 0 : max === r ? (g - b) / diff : max === g ? (b - r) / diff + 2 : (r - g) / diff + 4;
  return { h: (h * 60 + 360) % 360, s: max === 0 ? 0 : diff / max, v: max };
}

function hexFromHsv({ h, s, v }: Hsv) {
  const c = v * s, sector = (h % 360) / 60;
  const x = c * (1 - Math.abs(sector % 2 - 1)), m = v - c;
  const rgb = sector < 1 ? [c, x, 0] : sector < 2 ? [x, c, 0] : sector < 3 ? [0, c, x] : sector < 4 ? [0, x, c] : sector < 5 ? [x, 0, c] : [c, 0, x];
  return `#${rgb.map((channel) => Math.round((channel + m) * 255).toString(16).padStart(2, "0")).join("").toUpperCase()}`;
}

function ColorPresets({ tokens, value, onChange, disabled }: { tokens: CSSStyleDeclaration; value: string; onChange: (value: string) => void; disabled?: boolean }) {
  return <div className="ctl-color-presets" role="group" aria-label="Preset colours">{presets.map(([label, token]) => {
    const hex = tokens.getPropertyValue(token).trim().toUpperCase();
    return <Tooltip label={label} key={token}><button type="button" className="ctl-swatch ctl-preset" style={{ backgroundColor: `var(${token})` }}
      disabled={disabled} aria-label={label} aria-pressed={hex === value.toUpperCase()} onClick={() => onChange(hex)} /></Tooltip>;
  })}</div>;
}

export interface ColorPickerProps {
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
}

export function ColorPicker({ value, onChange, disabled }: ColorPickerProps) {
  const [last, setLast] = useState<{ hex: string; hsv: Hsv } | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [error, setError] = useState(false);
  const tokens = getComputedStyle(document.documentElement);
  const current = value.toUpperCase();
  const { h, s, v } = last?.hex === current ? last.hsv : hsvFromHex(current);
  const id = useId();

  const setColor = (hsv: Hsv) => {
    const next = hexFromHsv(hsv);
    setLast({ hex: next, hsv });
    setDraft(null);
    setError(false);
    if (next !== current) onChange(next);
  };
  const commitHex = (text: string | null) => {
    if (text === null) return;
    const valid = hexValue.exec(text.trim());
    if (!valid) { setError(true); return; }
    const next = `#${valid[1].toUpperCase()}`;
    setDraft(null);
    setError(false);
    if (next !== current) onChange(next);
  };
  const squarePointer = (event: PointerEvent<HTMLDivElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    setColor({ h, s: clamp((event.clientX - box.left) / box.width, 0, 1), v: 1 - clamp((event.clientY - box.top) / box.height, 0, 1) });
  };
  const saturation = Math.round(s * 100);
  const brightness = Math.round(v * 100);
  return <div className="ctl-color-picker">
    <ColorPresets tokens={tokens} value={value} disabled={disabled} onChange={commitHex} />
    <div className="ctl-color-plane" role="slider" tabIndex={disabled ? -1 : 0} aria-disabled={disabled} aria-label="Saturation and brightness"
      aria-valuemin={0} aria-valuemax={100} aria-valuenow={saturation} aria-valuetext={`${saturation}% saturation, ${brightness}% brightness`}
      style={{ "--picker-hue": `hsl(${h} 100% 50%)` } as CSSProperties}
      onPointerDown={(event) => {
        if (disabled || !event.isPrimary || event.button !== 0) return;
        event.currentTarget.focus();
        event.currentTarget.setPointerCapture(event.pointerId);
        squarePointer(event);
      }} onPointerMove={(event) => {
        if (!disabled && event.currentTarget.hasPointerCapture(event.pointerId)) squarePointer(event);
      }} onKeyDown={(event) => {
        if (disabled) return;
        const step = event.shiftKey ? .1 : .01;
        const next = { h, s, v };
        switch (event.key) {
          case "ArrowLeft": next.s = clamp(s - step, 0, 1); break;
          case "ArrowRight": next.s = clamp(s + step, 0, 1); break;
          case "ArrowDown": next.v = clamp(v - step, 0, 1); break;
          case "ArrowUp": next.v = clamp(v + step, 0, 1); break;
          default: return;
        }
        event.preventDefault(); setColor(next);
      }}>
      <span style={{ transform: `translate(${saturation}%, ${100 - brightness}%)` }} aria-hidden="true"><i style={{ backgroundColor: current }} /></span>
    </div>
    <Slider className="ctl-hue" showValue={false} disabled={disabled} aria-label="Hue" min={0} max={360} value={Math.round(h)} onChange={(next) => setColor({ h: next, s, v })} />
    <label className="ctl-hex" htmlFor={id}>Hex</label>
    <TextField id={id} mono disabled={disabled} value={draft ?? current} autoComplete="off" spellCheck={false}
      error={error ? "Enter a six-digit hex colour." : undefined} onChange={(event) => { setDraft(event.target.value); setError(false); }}
      onBlur={() => commitHex(draft)} onKeyDown={(event) => {
        if (event.key === "Enter") { event.preventDefault(); commitHex(draft); }
        if (event.key === "Escape" && draft !== null) { event.preventDefault(); setDraft(null); setError(false); }
      }} />
  </div>;
}

export interface ColorWellProps extends ColorPickerProps {
  label?: string;
  presets?: boolean;
  error?: ReactNode;
  id?: string;
  "aria-label"?: string;
}

export function ColorWell({ value, onChange, disabled, label = "Choose colour", presets: showPresets, error, id, "aria-label": ariaLabel }: ColorWellProps) {
  const anchor = useRef<HTMLButtonElement>(null);
  const [expanded, setExpanded] = useState(false);
  const dialogId = useId();
  const open = expanded && !disabled;
  return <div className="ctl-color-stack">
    <div className="ctl-color-well">
      {showPresets && <>
        <ColorPresets tokens={getComputedStyle(document.documentElement)} value={value} disabled={disabled} onChange={onChange} />
        <span className="ctl-color-divider" aria-hidden="true" />
      </>}
      <Tooltip label={label}><button id={id} ref={anchor} type="button" className="ctl-swatch ctl-custom-swatch" disabled={disabled}
        style={{ backgroundColor: value }} aria-label={ariaLabel ?? label} aria-invalid={error ? true : undefined} aria-describedby={error ? `${dialogId}-error` : undefined}
        aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? dialogId : undefined} onClick={() => setExpanded(!open)} /></Tooltip>
      <Popover anchorRef={anchor} open={open} onClose={() => setExpanded(false)} autoFocus className="ctl-color-popover" role="dialog" id={dialogId} aria-label={ariaLabel ?? label}>
        <ColorPicker value={value} onChange={onChange} />
      </Popover>
    </div>
    {error && <div className="ctl-error" id={`${dialogId}-error`} role="alert">{error}</div>}
  </div>;
}
