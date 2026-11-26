import type { ReactNode } from "react";
import { Toggle } from "./components/app/Toggle";
import { Input } from "./components/ui/input";
import type { AngleId, Choice, FormatId, FormSpec, MediaSpec, Num, OptionsInput, PresetId } from "./operation-types";

/** Editable values keyed by control. Numbers stay text while typing and are parsed on submit. */
export type Draft = Record<string, string | boolean>;

/** A message for the user; the dialog stays open. */
export class FormError extends Error {}

const text = (draft: Draft, key: string) => String(draft[key] ?? "");
const flag = (draft: Draft, key: string) => draft[key] === true;

/** Starting values: exactly the defaults the backend sent. */
export function initialDraft(spec: FormSpec): Draft {
  const media = (media: MediaSpec): Draft => ({
    preset: media.preset,
    video: String(media.video_kbps?.value ?? 0),
    audio: String(media.audio_kbps.value),
  });
  switch (spec.form) {
    case "convert":
      return { format: spec.format ?? "", lossy: spec.lossy, quality: String(spec.quality.value) };
    case "convert_media":
      return { format: spec.format ?? "", ...media(spec) };
    case "compress":
      return { lossy: false, quality: String(spec.quality.value) };
    case "compress_media":
      return media(spec);
    case "change_bitrate":
      return { bitrate: String(spec.bitrate_kbps.value) };
    case "resize":
      return { width: String(spec.width.value), height: String(spec.height.value), aspect: spec.preserve_aspect };
    case "crop":
      return { x: String(spec.x.value), y: String(spec.y.value), width: String(spec.width.value), height: String(spec.height.value) };
    case "rotate":
      return { angle: spec.angle };
    case "trim":
      return { start: String(spec.start_seconds.value), end: String(spec.end_seconds.value) };
    case "extract_frames":
      return { interval: String(spec.interval_ms.value), max: String(spec.max_frames.value), format: spec.format ?? "" };
    case "pages":
      return { pages: spec.pages };
    case "create_archive":
      return { format: spec.format ?? "", level: String(spec.level.value) };
    case "rename":
      return { pattern: spec.pattern, number: String(spec.start_number.value) };
    case "confirm":
      return {};
  }
}

const whole = (raw: string, bounds: Num, label: string): number => {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) throw new FormError(`${label} must be a whole number`);
  const value = Number(trimmed);
  if (value < bounds.min || value > bounds.max) {
    throw new FormError(`${label} must be between ${bounds.min} and ${bounds.max}`);
  }
  return value;
};

const positive = (raw: string, bounds: Num, label: string): number => {
  if (whole(raw, { ...bounds, min: 0 }, label) === 0) throw new FormError(`${label} must be greater than zero`);
  return whole(raw, bounds, label);
};

const format = (draft: Draft): FormatId => {
  const value = text(draft, "format");
  if (value === "") throw new FormError("Choose an output format");
  return value as FormatId;
};

/** Custom bitrates are only read for the custom preset; other presets send the untouched defaults. */
const encoding = (media: MediaSpec, draft: Draft) => {
  const preset = text(draft, "preset") as PresetId;
  if (preset !== "custom") return { preset, video_kbps: media.video_kbps?.value ?? 0, audio_kbps: media.audio_kbps.value };
  return {
    preset,
    video_kbps: media.video_kbps ? whole(text(draft, "video"), media.video_kbps, "Video bitrate") : 0,
    audio_kbps: whole(text(draft, "audio"), media.audio_kbps, "Audio bitrate"),
  };
};

/** Turn the draft into the typed submission, or throw a FormError. Rust validates everything again. */
export function buildOptions(spec: FormSpec, draft: Draft): OptionsInput {
  switch (spec.form) {
    case "convert": {
      const lossy = flag(draft, "lossy");
      return {
        form: "convert",
        format: format(draft),
        lossy,
        quality: lossy ? whole(text(draft, "quality"), spec.quality, "Quality") : spec.quality.value,
      };
    }
    case "convert_media":
      return { form: "convert_media", format: format(draft), ...encoding(spec, draft) };
    case "compress": {
      const lossy = spec.lossy_available && flag(draft, "lossy");
      return {
        form: "compress",
        lossy,
        quality: lossy ? whole(text(draft, "quality"), spec.quality, "Lossy quality") : spec.quality.value,
      };
    }
    case "compress_media":
      return { form: "compress_media", ...encoding(spec, draft) };
    case "change_bitrate":
      return { form: "change_bitrate", bitrate_kbps: positive(text(draft, "bitrate"), spec.bitrate_kbps, "Bitrate") };
    case "resize":
      return {
        form: "resize",
        width: whole(text(draft, "width"), spec.width, "Width"),
        height: whole(text(draft, "height"), spec.height, "Height"),
        preserve_aspect: flag(draft, "aspect"),
      };
    case "crop":
      return {
        form: "crop",
        x: whole(text(draft, "x"), spec.x, "X"),
        y: whole(text(draft, "y"), spec.y, "Y"),
        width: positive(text(draft, "width"), spec.width, "Crop width"),
        height: positive(text(draft, "height"), spec.height, "Crop height"),
      };
    case "rotate":
      return { form: "rotate", angle: text(draft, "angle") as AngleId };
    case "trim":
      return {
        form: "trim",
        start_seconds: whole(text(draft, "start"), spec.start_seconds, "Start time"),
        end_seconds: positive(text(draft, "end"), spec.end_seconds, "End time"),
      };
    case "extract_frames":
      return {
        form: "extract_frames",
        interval_ms: positive(text(draft, "interval"), spec.interval_ms, "Interval"),
        max_frames: whole(text(draft, "max"), spec.max_frames, "Maximum frames"),
        format: format(draft),
      };
    case "pages": {
      const pages = text(draft, "pages");
      if (pages.trim() === "") throw new FormError("Enter at least one page or range");
      if (pages.length > spec.max_chars) throw new FormError(`Page selection must be at most ${spec.max_chars} characters`);
      return { form: "pages", pages };
    }
    case "create_archive":
      return {
        form: "create_archive",
        format: format(draft),
        level: whole(text(draft, "level"), spec.level, "Compression level"),
      };
    case "rename": {
      const pattern = text(draft, "pattern");
      if (pattern.length > spec.max_chars) throw new FormError(`Pattern must be at most ${spec.max_chars} characters`);
      return {
        form: "rename",
        pattern,
        start_number: whole(text(draft, "number"), spec.start_number, "Start number"),
      };
    }
    case "confirm":
      return { form: "confirm" };
  }
}

export function NumberField({
  id,
  label,
  bounds,
  value,
  onChange,
  disabled,
  hint,
}: {
  id: string;
  label: string;
  bounds: Num;
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
  hint?: string;
}) {
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <Input
        id={id}
        type="number"
        inputMode="numeric"
        step={1}
        min={bounds.min}
        max={bounds.max}
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      />
      {hint && <small>{hint}</small>}
    </div>
  );
}

export function ChoiceField<T extends string>({
  id,
  label,
  choices,
  value,
  onChange,
  disabled,
}: {
  id: string;
  label: string;
  choices: readonly Choice<T>[];
  value: string;
  onChange: (value: T) => void;
  disabled?: boolean;
}) {
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <select id={id} value={value} disabled={disabled || choices.length === 0} onChange={(event) => onChange(event.target.value as T)}>
        {choices.map((choice) => (
          <option key={choice.id} value={choice.id}>
            {choice.label}
          </option>
        ))}
      </select>
    </div>
  );
}

export function OperationFields({
  spec,
  draft,
  set,
  busy,
  label,
  count,
}: {
  spec: FormSpec;
  draft: Draft;
  set: (key: string, value: string | boolean) => void;
  busy: boolean;
  label: string;
  count: number;
}) {
  const number = (key: string, title: string, bounds: Num, extra?: { disabled?: boolean; hint?: string }) => (
    <NumberField
      id={`op-${key}`}
      label={title}
      bounds={bounds}
      value={text(draft, key)}
      onChange={(value) => set(key, value)}
      disabled={busy || extra?.disabled}
      hint={extra?.hint}
    />
  );
  const formats = (choices: readonly Choice<FormatId>[], title: string): ReactNode => (
    <>
      <ChoiceField id="op-format" label={title} choices={choices} value={text(draft, "format")} onChange={(value) => set("format", value)} disabled={busy} />
      {choices.length === 0 && <p className="op-note">No output formats are available for this file type.</p>}
    </>
  );
  const encodingFields = (media: MediaSpec) => {
    const custom = text(draft, "preset") === "custom";
    return (
      <>
        <ChoiceField id="op-preset" label="Encoding preset" choices={media.presets} value={text(draft, "preset")} onChange={(value) => set("preset", value)} disabled={busy} />
        <div className="op-pair">
          {media.video_kbps && number("video", "Video bitrate (kbps)", media.video_kbps, { disabled: !custom })}
          {number("audio", "Audio bitrate (kbps)", media.audio_kbps, { disabled: !custom })}
        </div>
      </>
    );
  };

  switch (spec.form) {
    case "convert":
      return (
        <>
          {formats(spec.formats, "Output format")}
          <Toggle checked={flag(draft, "lossy")} onChange={(value) => set("lossy", value)} disabled={busy}>
            Lossy compression
          </Toggle>
          {number("quality", "Quality", spec.quality)}
        </>
      );
    case "convert_media":
      return (
        <>
          {formats(spec.formats, "Output format")}
          {encodingFields(spec)}
        </>
      );
    case "compress":
      return spec.lossy_available ? (
        <>
          <Toggle checked={flag(draft, "lossy")} onChange={(value) => set("lossy", value)} disabled={busy}>
            Lossy compression
          </Toggle>
          {number("quality", "Lossy quality", spec.quality)}
        </>
      ) : (
        <p className="op-note">Lossless compression preserves every selected file.</p>
      );
    case "compress_media":
      return encodingFields(spec);
    case "change_bitrate":
      return number("bitrate", "Bitrate (kbps)", spec.bitrate_kbps);
    case "resize":
      return (
        <>
          <Toggle checked={flag(draft, "aspect")} onChange={(value) => set("aspect", value)} disabled={busy}>
            Preserve aspect ratio
          </Toggle>
          <div className="op-pair">
            {number("width", "Width (0 = auto)", spec.width)}
            {number("height", "Height (0 = auto)", spec.height)}
          </div>
        </>
      );
    case "crop":
      return (
        <>
          <div className="op-pair">
            {number("x", "X", spec.x)}
            {number("y", "Y", spec.y)}
          </div>
          <div className="op-pair">
            {number("width", "Width", spec.width)}
            {number("height", "Height", spec.height)}
          </div>
        </>
      );
    case "rotate":
      return <ChoiceField id="op-angle" label="Angle" choices={spec.angles} value={text(draft, "angle")} onChange={(value) => set("angle", value)} disabled={busy} />;
    case "trim":
      return (
        <div className="op-pair">
          {number("start", "Start (seconds)", spec.start_seconds)}
          {number("end", "End (seconds)", spec.end_seconds)}
        </div>
      );
    case "extract_frames":
      return (
        <>
          <div className="op-pair">
            {number("interval", "Interval (ms)", spec.interval_ms)}
            {number("max", "Maximum (0 = all)", spec.max_frames)}
          </div>
          {formats(spec.formats, "Format")}
        </>
      );
    case "pages":
      return (
        <div className="field">
          <label htmlFor="op-pages">Pages</label>
          <Input
            id="op-pages"
            value={text(draft, "pages")}
            placeholder={spec.placeholder}
            maxLength={spec.max_chars}
            autoFocus
            autoComplete="off"
            spellCheck={false}
            disabled={busy}
            onChange={(event) => set("pages", event.target.value)}
          />
        </div>
      );
    case "create_archive":
      return (
        <>
          {formats(spec.formats, "Format")}
          {number("level", "Compression level", spec.level)}
        </>
      );
    case "rename":
      return (
        <>
          <div className="field">
            <label htmlFor="op-pattern">Pattern</label>
            <Input
              id="op-pattern"
              value={text(draft, "pattern")}
              maxLength={spec.max_chars}
              autoFocus
              autoComplete="off"
              spellCheck={false}
              disabled={busy}
              onChange={(event) => set("pattern", event.target.value)}
            />
          </div>
          {number("number", "Start number", spec.start_number)}
        </>
      );
    case "confirm":
      return (
        <p className="op-note">
          Run {label} on {count} item{count === 1 ? "" : "s"}?
        </p>
      );
  }
}
