import { NumberField, Select, SettingsRow, Switch, TextField } from "@/components/ui";
import type { AngleId, Choice, FormatId, FormSpec, MediaSpec, Num, OptionsInput, PresetId } from "./operation-types";

/** Editable values keyed by control. Numbers stay text while typing and are parsed on submit. */
export type Draft = Record<string, string | boolean>;

type FieldErrors = Record<string, string>;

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

export function wholeNumberError(raw: string, min: number, max: number) {
  if (!/^\d+$/.test(raw.trim())) return "Enter a whole number.";
  const value = Number(raw);
  if (value < min || value > max) return `Enter a number from ${min} to ${max}.`;
}

function pageError(pages: string, maxChars: number) {
  if (pages.length > maxChars) return `Use at most ${maxChars} characters.`;
  let selected = 0;
  for (const part of pages.split(",")) {
    if (!part.trim()) continue;
    const match = /^\s*(\+?\d+)(?:\s*-\s*(\+?\d+))?\s*$/.exec(part);
    if (!match) return "Enter page numbers or ranges, for example “1-3, 5”.";
    const start = Number(match[1]);
    const end = Number(match[2] ?? match[1]);
    if (start < 1 || end < start || end > 0xffff_ffff) return "Page ranges must start at 1 or higher and go in ascending order.";
    selected += end - start + 1;
  }
  if (selected === 0) return "Enter at least one page or range.";
  // Mirrors MAX_SELECTED_PAGES; the engine also checks against the actual document.
  if (selected > 100_000) return "Select no more than 100,000 pages.";
}

export function validateOperation(spec: FormSpec, draft: Draft): { options: OptionsInput | null; errors: FieldErrors } {
  const errors: FieldErrors = {};
  const whole = (key: string, bounds: Num, min = bounds.min) => {
    const raw = text(draft, key);
    const error = wholeNumberError(raw, min, bounds.max);
    if (error) errors[key] = error;
    return Number(raw);
  };
  const format = () => {
    const value = text(draft, "format");
    if (!value) errors.format = "Choose an output format.";
    return value as FormatId;
  };
  // Hidden custom bitrates never affect other encoding presets.
  const encoding = (media: MediaSpec) => {
    const preset = text(draft, "preset") as PresetId;
    return {
      preset,
      video_kbps: media.video_kbps == null ? 0 : preset === "custom" ? whole("video", media.video_kbps) : media.video_kbps.value,
      audio_kbps: preset === "custom" ? whole("audio", media.audio_kbps) : media.audio_kbps.value,
    };
  };
  const build = (): OptionsInput => {
    switch (spec.form) {
      case "convert": {
        const lossy = flag(draft, "lossy");
        return { form: "convert", format: format(), lossy, quality: lossy ? whole("quality", spec.quality) : spec.quality.value };
      }
      case "convert_media":
        return { form: "convert_media", format: format(), ...encoding(spec) };
      case "compress": {
        const lossy = spec.lossy_available && flag(draft, "lossy");
        return { form: "compress", lossy, quality: lossy ? whole("quality", spec.quality) : spec.quality.value };
      }
      case "compress_media":
        return { form: "compress_media", ...encoding(spec) };
      case "change_bitrate":
        return { form: "change_bitrate", bitrate_kbps: whole("bitrate", spec.bitrate_kbps, Math.max(1, spec.bitrate_kbps.min)) };
      case "resize": {
        const width = whole("width", spec.width);
        const height = whole("height", spec.height);
        if (!errors.width && !errors.height && width === 0 && height === 0) errors.height = "Set a width or height greater than zero.";
        return { form: "resize", width, height, preserve_aspect: flag(draft, "aspect") };
      }
      case "crop":
        return { form: "crop", x: whole("x", spec.x), y: whole("y", spec.y),
          width: whole("width", spec.width, Math.max(1, spec.width.min)),
          height: whole("height", spec.height, Math.max(1, spec.height.min)) };
      case "rotate":
        return { form: "rotate", angle: text(draft, "angle") as AngleId };
      case "trim": {
        const start = whole("start", spec.start_seconds);
        const end = whole("end", spec.end_seconds, Math.max(1, spec.end_seconds.min));
        if (!errors.start && !errors.end && start >= end) errors.end = "End time must be after the start time.";
        return { form: "trim", start_seconds: start, end_seconds: end };
      }
      case "extract_frames":
        return { form: "extract_frames", interval_ms: whole("interval", spec.interval_ms, Math.max(1, spec.interval_ms.min)),
          max_frames: whole("max", spec.max_frames), format: format() };
      case "pages": {
        const pages = text(draft, "pages");
        const error = pageError(pages, spec.max_chars);
        if (error) errors.pages = error;
        return { form: "pages", pages };
      }
      case "create_archive":
        return { form: "create_archive", format: format(), level: whole("level", spec.level) };
      case "rename": {
        const pattern = text(draft, "pattern");
        if (!pattern) errors.pattern = "Enter a filename pattern.";
        else if (/[\\/]/.test(pattern)) errors.pattern = "File names can’t contain a slash or backslash.";
        else if (/\p{Cc}/u.test(pattern)) errors.pattern = "File names can’t contain control characters.";
        else if (pattern === "." || pattern === "..") errors.pattern = "Choose a name other than “.” or “..”.";
        else if (pattern.length > spec.max_chars) errors.pattern = `Use at most ${spec.max_chars} characters.`;
        return { form: "rename", pattern, start_number: whole("number", spec.start_number) };
      }
      case "confirm":
        return { form: "confirm" };
    }
  };
  const options = build();
  return { options: Object.keys(errors).length ? null : options, errors };
}

export function ToolNumberField({ id, label, bounds, value, onChange, disabled, unit, error }: {
  id: string;
  label: string;
  bounds: Num;
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
  unit?: string;
  error?: string;
}) {
  const parsed = Number(value);
  const stepBase = wholeNumberError(value, bounds.min, bounds.max) ? bounds.value : parsed;
  return <SettingsRow label={label} htmlFor={id} control={
    <NumberField id={id} value={stepBase} min={bounds.min} max={bounds.max} unit={unit}
      disabled={disabled} error={error} text={{ value, onChange }} />
  } />;
}

export function ChoiceField<T extends string>({ id, label, choices, value, onChange, disabled, error }: {
  id: string;
  label: string;
  choices: readonly Choice<T>[];
  value: string;
  onChange: (value: T) => void;
  disabled?: boolean;
  error?: string;
}) {
  return <SettingsRow label={label} htmlFor={id} control={
    <Select<T> id={id} aria-label={label} options={choices.map(({ id, label }) => ({ value: id, label }))}
      value={value as T} onChange={onChange} disabled={disabled || choices.length === 0}
      aria-invalid={Boolean(error)} aria-describedby={error ? `${id}-error` : undefined} />
  } error={error && <span id={`${id}-error`}>{error}</span>} />;
}

export function OperationFields({
  spec,
  draft,
  set,
  errors,
  busy,
  label,
  count,
}: {
  spec: FormSpec;
  draft: Draft;
  errors: FieldErrors;
  set: (key: string, value: string | boolean) => void;
  busy: boolean;
  label: string;
  count: number;
}) {
  const number = (key: string, title: string, bounds: Num, disabled = false, unit?: string) => (
    <ToolNumberField id={`op-${key}`} label={title} bounds={bounds} value={text(draft, key)}
      onChange={(value) => set(key, value)} disabled={busy || disabled} unit={unit} error={errors[key]} />
  );
  const toggle = (key: string, title: string) => (
    <SettingsRow label={title} htmlFor={`op-${key}`} control={
      <Switch id={`op-${key}`} checked={flag(draft, key)} onChange={(value) => set(key, value)} disabled={busy} />
    } />
  );
  const formats = (choices: readonly Choice<FormatId>[], title: string) => (
    <ChoiceField id="op-format" label={title} choices={choices} value={text(draft, "format")} onChange={(value) => set("format", value)}
      disabled={busy} error={choices.length ? errors.format : "No output formats are available for this file type."} />
  );
  const encodingFields = (media: MediaSpec) => {
    const custom = text(draft, "preset") === "custom";
    return (
      <>
        <ChoiceField id="op-preset" label="Encoding preset" choices={media.presets} value={text(draft, "preset")} onChange={(value) => set("preset", value)} disabled={busy} />
        {media.video_kbps && number("video", "Video bitrate", media.video_kbps, !custom, "kbps")}
        {number("audio", "Audio bitrate", media.audio_kbps, !custom, "kbps")}
      </>
    );
  };

  switch (spec.form) {
    case "convert":
      return (
        <>
          {formats(spec.formats, "Output format")}
          {toggle("lossy", "Lossy compression")}
          {number("quality", "Quality", spec.quality, !flag(draft, "lossy"))}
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
          {toggle("lossy", "Lossy compression")}
          {number("quality", "Lossy quality", spec.quality, !flag(draft, "lossy"))}
        </>
      ) : (
        <p className="tool-note">Lossless compression preserves every selected file.</p>
      );
    case "compress_media":
      return encodingFields(spec);
    case "change_bitrate":
      return number("bitrate", "Bitrate", spec.bitrate_kbps, false, "kbps");
    case "resize":
      return (
        <>
          {toggle("aspect", "Preserve aspect ratio")}
          {number("width", "Width (0 = auto)", spec.width, false, "px")}
          {number("height", "Height (0 = auto)", spec.height, false, "px")}
        </>
      );
    case "crop":
      return (
        <>
          {number("x", "X", spec.x, false, "px")}
          {number("y", "Y", spec.y, false, "px")}
          {number("width", "Width", spec.width, false, "px")}
          {number("height", "Height", spec.height, false, "px")}
        </>
      );
    case "rotate":
      return <ChoiceField id="op-angle" label="Angle" choices={spec.angles} value={text(draft, "angle")} onChange={(value) => set("angle", value)} disabled={busy} />;
    case "trim":
      return (
        <>
          {number("start", "Start", spec.start_seconds, false, "s")}
          {number("end", "End", spec.end_seconds, false, "s")}
        </>
      );
    case "extract_frames":
      return (
        <>
          {number("interval", "Interval", spec.interval_ms, false, "ms")}
          {number("max", "Maximum (0 = all)", spec.max_frames)}
          {formats(spec.formats, "Format")}
        </>
      );
    case "pages":
      return (
        <SettingsRow label="Pages" htmlFor="op-pages" control={
          <TextField id="op-pages" value={text(draft, "pages")} placeholder={spec.placeholder}
            maxLength={spec.max_chars} autoFocus autoComplete="off" spellCheck={false}
            disabled={busy} error={errors.pages} onChange={(event) => set("pages", event.target.value)} />
        } />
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
          <SettingsRow label="Filename pattern" hint="Use {name} for the original name and {n} for the number."
            htmlFor="op-pattern" control={
              <TextField id="op-pattern" value={text(draft, "pattern")} maxLength={spec.max_chars}
                autoFocus autoComplete="off" spellCheck={false} disabled={busy} error={errors.pattern}
                onChange={(event) => set("pattern", event.target.value)} />
            } />
          {number("number", "Start number", spec.start_number)}
        </>
      );
    case "confirm":
      return (
        <p className="tool-note">
          Run {label} on {count} item{count === 1 ? "" : "s"}?
        </p>
      );
  }
}
