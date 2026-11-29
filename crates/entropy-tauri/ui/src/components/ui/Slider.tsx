import { useId, type PointerEvent, type ReactNode } from "react";
import { clamp } from "@/lib/glassLoop";
import { cn } from "@/lib/utils";
import { NumberField } from "./Fields";
import { boundedStep } from "./Choices";

export interface SliderProps {
  value: number;
  min: number;
  max: number;
  step?: number;
  unit?: string;
  onChange: (value: number) => void;
  disabled?: boolean;
  error?: ReactNode;
  showValue?: boolean;
  className?: string;
  id?: string;
  "aria-label"?: string;
  "aria-labelledby"?: string;
  "aria-describedby"?: string;
}

export function Slider({ value, min, max, step = 1, unit, onChange, disabled, error, showValue = true, className, "aria-describedby": description, ...aria }: SliderProps) {
  const errorId = useId();
  const position = max > min ? clamp((value - min) / (max - min), 0, 1) : 0;
  const set = (next: number) => {
    const rounded = boundedStep(next, min, max, step);
    if (rounded !== value) onChange(rounded);
  };
  const pointerValue = (event: PointerEvent<HTMLDivElement>) => {
    const track = event.currentTarget.firstElementChild?.getBoundingClientRect();
    if (track && track.width > 0) set(min + (max - min) * clamp((event.clientX - track.left) / track.width, 0, 1));
  };

  return <div className={cn("ctl-slider", className)} data-disabled={disabled} data-invalid={Boolean(error)}>
    <div {...aria} className="ctl-slider-hit" role="slider" aria-valuemin={min} aria-valuemax={max} aria-valuenow={value}
      aria-valuetext={unit ? `${value} ${unit}` : undefined} aria-disabled={disabled} aria-invalid={error ? true : undefined}
      aria-describedby={error ? [description, errorId].filter(Boolean).join(" ") : description} tabIndex={disabled ? -1 : 0}
      onPointerDown={(event) => {
        if (disabled || !event.isPrimary || event.button !== 0) return;
        event.currentTarget.focus();
        event.currentTarget.setPointerCapture(event.pointerId);
        pointerValue(event);
      }} onPointerMove={(event) => { if (!disabled && event.currentTarget.hasPointerCapture(event.pointerId)) pointerValue(event); }}
      onPointerUp={(event) => { if (!disabled && event.currentTarget.hasPointerCapture(event.pointerId)) pointerValue(event); }}
      onKeyDown={(event) => {
        if (disabled) return;
        let next: number;
        switch (event.key) {
          case "ArrowRight": case "ArrowUp": next = value + step; break;
          case "ArrowLeft": case "ArrowDown": next = value - step; break;
          case "PageUp": next = value + step * 10; break;
          case "PageDown": next = value - step * 10; break;
          case "Home": next = min; break;
          case "End": next = max; break;
          default: return;
        }
        event.preventDefault(); set(next);
      }}>
      <span className="ctl-slider-rail" aria-hidden="true">
        <span className="ctl-slider-fill" style={{ transform: `scaleX(${position})` }} />
        <span className="ctl-slider-position" style={{ transform: `translateX(${position * 100}%)` }}><span className="ctl-slider-thumb" /></span>
      </span>
    </div>
    {showValue && <NumberField aria-label={aria["aria-label"] ? `${aria["aria-label"]} value` : "Slider value"} aria-labelledby={aria["aria-labelledby"]}
      className="ctl-slider-value" value={value} min={min} max={max} step={step} unit={unit} disabled={disabled} onCommit={set} />}
    {error && <div className="ctl-error ctl-slider-error" id={errorId} role="alert">{error}</div>}
  </div>;
}
