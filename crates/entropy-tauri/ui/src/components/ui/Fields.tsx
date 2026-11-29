import { ChevronDown, ChevronUp, CircleAlert, Folder } from "lucide-react";
import { useId, useRef, useState, type InputHTMLAttributes, type ReactNode } from "react";
import { clamp } from "@/lib/glassLoop";
import { cn } from "@/lib/utils";
import { IconButton } from "./Buttons";

export interface TextFieldProps extends Omit<InputHTMLAttributes<HTMLInputElement>, "size"> {
  error?: ReactNode;
  mono?: boolean;
  suffix?: ReactNode;
  trailing?: ReactNode;
}

export function TextField({ error, mono, suffix, trailing, className, disabled, "aria-invalid": invalid, "aria-describedby": describedBy, ...props }: TextFieldProps) {
  const errorId = useId();
  return <div className={cn("ctl-field-stack", className)}>
    <div className="ctl-field" data-invalid={Boolean(error) || invalid === true || invalid === "true"} data-disabled={disabled} data-mono={mono}>
      <input type="text" {...props} disabled={disabled} aria-invalid={error ? true : invalid}
        aria-describedby={error ? [describedBy, errorId].filter(Boolean).join(" ") : describedBy} />
      {suffix != null && <span aria-hidden="true" className="ctl-field-suffix">{suffix}</span>}
      {error && <CircleAlert className="ctl-field-alert" strokeWidth={1.5} aria-hidden="true" />}
      {trailing}
    </div>
    {error && <div className="ctl-error" id={errorId} role="alert">{error}</div>}
  </div>;
}

export type NumberFieldProps = Omit<TextFieldProps, "type" | "value" | "defaultValue" | "onChange" | "onBlur" | "onKeyDown" | "min" | "max" | "step" | "suffix" | "trailing" | "mono"> & {
  value: number;
  min?: number;
  max?: number;
  step?: number;
  unit?: string;
} & (
  | { onCommit: (value: number) => void; text?: never }
  /** Let a form read and validate the raw edit as it is typed. */
  | { text: { value: string; onChange: (value: string) => void }; onCommit?: never }
);

const decimal = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$/;

export function NumberField({ value, min = -Infinity, max = Infinity, step = 1, unit, onCommit, text, error, disabled, readOnly, ...props }: NumberFieldProps) {
  const [draft, setDraft] = useState<string | null>(null);
  const [invalid, setInvalid] = useState(false);
  const pending = useRef<string | null>(null);
  const shown = text?.value ?? draft ?? String(value);
  const parse = (text: string) => decimal.test(text.trim()) ? Number(text) : NaN;
  const reset = () => { pending.current = null; setDraft(null); setInvalid(false); };
  const commit = () => {
    if (pending.current === null) return;
    const next = parse(pending.current);
    if (!Number.isFinite(next) || next < min || next > max) { setInvalid(true); return; }
    reset();
    if (next !== value) onCommit?.(next);
  };
  const adjust = (direction: number) => {
    const typed = text ? value : parse(shown);
    const base = Number.isFinite(typed) && typed >= min && typed <= max ? typed : value;
    const next = clamp(Number((base + direction * step).toPrecision(12)), min, max);
    if (text) {
      text.onChange(String(next));
      return;
    }
    reset();
    if (next !== value) onCommit?.(next);
  };
  const rangeMessage = Number.isFinite(min) && Number.isFinite(max) ? `Enter a number from ${min} to ${max}.`
    : Number.isFinite(min) ? `Enter ${min} or more.` : Number.isFinite(max) ? `Enter ${max} or less.` : "Enter a valid number.";
  return <TextField {...props} mono disabled={disabled} readOnly={readOnly} inputMode="decimal" value={shown} suffix={unit}
    error={!text && invalid ? error || rangeMessage : error} onChange={(event) => {
      if (text) {
        text.onChange(event.target.value);
        return;
      }
      pending.current = event.target.value;
      setDraft(pending.current);
      setInvalid(false);
    }} onBlur={commit} onKeyDown={(event) => {
      if (event.key === "Enter" && !text) { event.preventDefault(); commit(); }
      if (event.key === "Escape" && pending.current !== null) { event.preventDefault(); reset(); }
      if (!readOnly && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
        event.preventDefault(); adjust(event.key === "ArrowUp" ? 1 : -1);
      }
    }} trailing={<span className="ctl-stepper">
      <button type="button" disabled={disabled || readOnly || ((text ? shown === String(value) : draft === null) && value >= max)} tabIndex={-1} aria-label="Increase value"
        onPointerDown={(event) => event.preventDefault()} onClick={() => adjust(1)}><ChevronUp strokeWidth={1.5} aria-hidden="true" /></button>
      <button type="button" disabled={disabled || readOnly || ((text ? shown === String(value) : draft === null) && value <= min)} tabIndex={-1} aria-label="Decrease value"
        onPointerDown={(event) => event.preventDefault()} onClick={() => adjust(-1)}><ChevronDown strokeWidth={1.5} aria-hidden="true" /></button>
    </span>} />;
}

export interface PathFieldProps {
  value: string;
  onBrowse: () => void;
  placeholder?: string;
  disabled?: boolean;
  id?: string;
  error?: ReactNode;
  "aria-label"?: string;
}

export function PathField({ value, onBrowse, placeholder = "Beside the original file", disabled, error, ...props }: PathFieldProps) {
  return <TextField {...props} className="ctl-path" value={value} title={value || placeholder} placeholder={placeholder} disabled={disabled} error={error}
    dir={value ? "rtl" : "ltr"} readOnly mono trailing={<IconButton label="Choose folder" disabled={disabled} onClick={onBrowse}
      icon={<Folder strokeWidth={1.5} />} />} />;
}
