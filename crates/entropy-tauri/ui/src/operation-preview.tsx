import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { SettingsGroup } from "@/components/ui";
import type { Draft } from "./operation-form";
import type { OperationPayload } from "./operation-types";

/** Mirrors `operation_preview::MAX_PREVIEW_IMAGES`. */
const MAX_IMAGES = 12;
/** Frames shown along the trim timeline. */
const FILMSTRIP_FRAMES = 8;
/** Extract Frames previews this many stills; the count line covers the rest. */
const MAX_FRAME_PREVIEWS = 12;
/** Mirrors the engine's DEFAULT_EXTRACTED_FRAMES / MAX_EXTRACTED_FRAMES. */
const DEFAULT_FRAMES = 100;
const MAX_FRAMES = 256;
/** Typing in a number field waits this long before new frames are decoded. */
const SETTLE_MS = 300;

type MediaInfo = { duration_ms: number; has_video: boolean };
type SetField = (key: string, value: string) => void;

export function OperationPreview({ payload, draft, set, busy }: { payload: OperationPayload; draft: Draft; set: SetField; busy: boolean }) {
  switch (payload.form.form) {
    case "resize": case "crop": case "rotate":
      return <ImagePreviews payload={payload} draft={draft} />;
    case "trim":
      return <TrimPreview payload={payload} draft={draft} set={set} busy={busy} />;
    case "extract_frames":
      return <FramesPreview payload={payload} draft={draft} />;
    default:
      return null;
  }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

const whole = (draft: Draft, key: string) => {
  const raw = String(draft[key] ?? "").trim();
  return /^\d+$/.test(raw) ? Number(raw) : null;
};

function clock(ms: number) {
  const total = Math.max(0, Math.round(ms / 100)) / 10;
  const minutes = Math.floor(total / 60);
  const seconds = total - minutes * 60;
  const shown = Number.isInteger(seconds) ? String(seconds).padStart(2, "0") : seconds.toFixed(1).padStart(4, "0");
  return `${minutes}:${shown}`;
}

/** Wait until `value` stops changing for SETTLE_MS. */
function useSettled<T>(value: T) {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(value), SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [value]);
  return settled;
}

/** Object URLs for blobs, revoked when replaced or unmounted. */
function useObjectUrls() {
  const urls = useRef(new Set<string>());
  useEffect(() => () => {
    for (const url of urls.current) URL.revokeObjectURL(url);
  }, []);
  return {
    create(bytes: ArrayBuffer, type: string) {
      const url = URL.createObjectURL(new Blob([bytes], { type }));
      urls.current.add(url);
      return url;
    },
    revoke(url: string) {
      URL.revokeObjectURL(url);
      urls.current.delete(url);
    },
  };
}

function useMediaInfo(session: string) {
  const [info, setInfo] = useState<MediaInfo | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true;
    invoke<MediaInfo>("operation_media_info", { session })
      .then((loaded) => live && setInfo(loaded))
      .catch(() => live && setFailed(true));
    return () => { live = false; };
  }, [session]);
  return { info, failed };
}

/**
 * Decode frames at `times` one after another (the backend serializes them anyway),
 * keeping finished frames when the wanted set changes.
 */
function useFrames(session: string, times: readonly number[], enabled: boolean) {
  const urls = useObjectUrls();
  const cache = useRef(new Map<number, string | null>());
  const [, redraw] = useState(0);
  const key = times.join(",");
  useEffect(() => {
    if (!enabled) return;
    let live = true;
    void (async () => {
      for (const time of times) {
        if (!live) return;
        if (cache.current.has(time)) continue;
        try {
          const jpeg = await invoke<ArrayBuffer>("operation_media_frame", { session, timeMs: time });
          if (!live) return;
          cache.current.set(time, urls.create(jpeg, "image/jpeg"));
        } catch {
          if (!live) return;
          cache.current.set(time, null);
        }
        redraw((count) => count + 1);
      }
    })();
    return () => { live = false; };
    // `key` stands for `times`.
  }, [session, key, enabled]);
  // Drop frames nothing wants any more so a long session does not grow without bound.
  useEffect(() => {
    const wanted = new Set(times);
    for (const [time, url] of cache.current) {
      if (!wanted.has(time)) {
        if (url) urls.revoke(url);
        cache.current.delete(time);
      }
    }
  }, [key]);
  return (time: number) => cache.current.get(time);
}

/** A decoded still. Its accessible name says whether the picture is loading, shown or unavailable. */
function Still({ url, label }: { url: string | null | undefined; label: string }) {
  const state = url ? "" : url === null ? " (no preview)" : " (loading)";
  return <div className="opp-still" role={label ? "img" : undefined} aria-label={label ? label + state : undefined}>
    {url ? <img src={url} alt="" draggable={false} />
      : <span className="opp-still-empty">{url === null ? "No preview" : ""}</span>}
  </div>;
}

// ---------------------------------------------------------------------------
// Batch Resize / Crop / Rotate
// ---------------------------------------------------------------------------

type Thumb = { width: number; height: number; url: string } | null;

function useImageThumbs(session: string, count: number) {
  const urls = useObjectUrls();
  const [thumbs, setThumbs] = useState<(Thumb | undefined)[]>([]);
  useEffect(() => {
    let live = true;
    void (async () => {
      for (let index = 0; index < Math.min(count, MAX_IMAGES); index++) {
        let thumb: Thumb = null;
        try {
          const bytes = await invoke<ArrayBuffer>("operation_image_preview", { session, index });
          const header = new DataView(bytes, 0, 16);
          thumb = {
            width: header.getUint32(0, true),
            height: header.getUint32(4, true),
            url: urls.create(bytes.slice(16), "image/png"),
          };
        } catch {
          thumb = null;
        }
        if (!live) return;
        setThumbs((current) => { const next = [...current]; next[index] = thumb; return next; });
      }
    })();
    return () => { live = false; };
  }, [session, count]);
  return thumbs;
}

function resized(width: number, height: number, draft: Draft) {
  const w = whole(draft, "width") ?? 0;
  const h = whole(draft, "height") ?? 0;
  const keep = draft.aspect === true;
  if (!w && !h) return null;
  // Mirrors the engine's compute_resize_dimensions.
  if (w && h) {
    if (!keep) return [w, h];
    const scale = Math.min(w / width, h / height);
    return [Math.max(1, Math.round(width * scale)), Math.max(1, Math.round(height * scale))];
  }
  if (w) return [w, keep ? Math.max(1, Math.round(height * (w / width))) : height];
  return [keep ? Math.max(1, Math.round(width * (h / height))) : width, h];
}

const TURNS: Record<string, number> = { cw90: 90, half: 180, ccw90: 270 };

function ImageTile({ thumb, form, draft, index }: { thumb: Thumb | undefined; form: string; draft: Draft; index: number }) {
  const label = `Image ${index + 1}`;
  if (thumb === undefined) return <figure className="opp-tile"><Still url={undefined} label={label} /><figcaption className="opp-caption">Loading…</figcaption></figure>;
  if (thumb === null) return <figure className="opp-tile"><Still url={null} label={label} /><figcaption className="opp-caption">No preview</figcaption></figure>;
  const { width, height, url } = thumb;
  const size = `${width}×${height}`;

  if (form === "crop") {
    const x = whole(draft, "x") ?? 0, y = whole(draft, "y") ?? 0;
    const w = whole(draft, "width") ?? 0, h = whole(draft, "height") ?? 0;
    const fits = w > 0 && h > 0 && x + w <= width && y + h <= height;
    const box = { left: `${(x / width) * 100}%`, top: `${(y / height) * 100}%`,
      width: `${(Math.min(w, Math.max(0, width - x)) / width) * 100}%`, height: `${(Math.min(h, Math.max(0, height - y)) / height) * 100}%` };
    return <figure className="opp-tile">
      <div className="opp-frame" style={{ aspectRatio: `${width} / ${height}` }} role="img" aria-label={`${label}, ${size}`}>
        <img src={url} alt="" draggable={false} />
        {w > 0 && h > 0 && x < width && y < height && <span className="opp-crop" data-fits={fits} style={box} />}
      </div>
      <figcaption className="opp-caption" data-warning={!fits || undefined}>
        {fits ? `${size} → ${w}×${h}` : `${size}: the crop box doesn’t fit, so this image will be skipped`}
      </figcaption>
    </figure>;
  }

  if (form === "rotate") {
    const turn = TURNS[String(draft.angle)] ?? 0;
    const quarter = turn % 180 !== 0;
    const frame = quarter ? `${height} / ${width}` : `${width} / ${height}`;
    const image = quarter
      ? { width: `${(width / height) * 100}%`, height: `${(height / width) * 100}%` }
      : { width: "100%", height: "100%" };
    return <figure className="opp-tile">
      <div className="opp-frame" style={{ aspectRatio: frame }} role="img" aria-label={`${label}, rotated ${turn === 270 ? "90° counter-clockwise" : `${turn}°`}`}>
        <img className="opp-rotated" src={url} alt="" draggable={false} style={{ ...image, transform: `translate(-50%, -50%) rotate(${turn}deg)` }} />
      </div>
      <figcaption className="opp-caption">{quarter ? `${size} → ${height}×${width}` : size}</figcaption>
    </figure>;
  }

  const target = resized(width, height, draft);
  return <figure className="opp-tile">
    <div className="opp-frame" style={{ aspectRatio: `${width} / ${height}` }} role="img" aria-label={`${label}, ${size}`}>
      <img src={url} alt="" draggable={false} />
    </div>
    <figcaption className="opp-caption">{target ? `${size} → ${target[0]}×${target[1]}` : size}</figcaption>
  </figure>;
}

function ImagePreviews({ payload, draft }: { payload: OperationPayload; draft: Draft }) {
  const thumbs = useImageThumbs(payload.session, payload.file_count);
  const shown = Math.min(payload.file_count, MAX_IMAGES);
  return <SettingsGroup title="Preview">
    <div className="opp-body">
      <div className="opp-grid">
        {Array.from({ length: shown }, (_, index) =>
          <ImageTile key={index} index={index} thumb={thumbs[index]} form={payload.form.form} draft={draft} />)}
      </div>
      {payload.file_count > shown && <p className="tool-note">Showing {shown} of {payload.file_count} images. Every image gets the same settings.</p>}
    </div>
  </SettingsGroup>;
}

// ---------------------------------------------------------------------------
// Trim
// ---------------------------------------------------------------------------

function TrimPreview({ payload, draft, set, busy }: { payload: OperationPayload; draft: Draft; set: SetField; busy: boolean }) {
  const { info, failed } = useMediaInfo(payload.session);
  const [focus, setFocus] = useState<"start" | "end">("start");
  const durationS = info ? Math.max(1, Math.ceil(info.duration_ms / 1000)) : 0;
  const start = Math.min(whole(draft, "start") ?? 0, durationS);
  const end = Math.min(whole(draft, "end") ?? durationS, durationS);
  const video = info?.has_video === true;

  // A generic default End past the clip's end becomes the clip's end; user input is never replaced.
  const seeded = useRef(false);
  useEffect(() => {
    if (!info || seeded.current || payload.form.form !== "trim") return;
    seeded.current = true;
    const fallback = payload.form.end_seconds.value;
    if (whole(draft, "end") === fallback && fallback > durationS) set("end", String(durationS));
  }, [info]);

  const strip = useMemo(() => info
    ? Array.from({ length: FILMSTRIP_FRAMES }, (_, i) => Math.round(((i + 0.5) / FILMSTRIP_FRAMES) * info.duration_ms))
    : [], [info]);
  // A frame exactly at the end lies past the last picture; show the one just before it.
  const focusMs = useSettled(info ? Math.min((focus === "start" ? start : end) * 1000, Math.max(0, info.duration_ms - 100)) : 0);
  const frame = useFrames(payload.session, useMemo(() => (video ? [focusMs, ...strip] : []), [video, focusMs, strip]), video);

  if (failed) return <SettingsGroup title="Preview"><p className="tool-note opp-body">This file can’t be previewed. Enter the times below.</p></SettingsGroup>;
  if (!info) return <SettingsGroup title="Preview"><p className="tool-note opp-body" role="status">Reading the file…</p></SettingsGroup>;

  const selected = Math.max(0, end - start);
  return <SettingsGroup title="Preview">
    <div className="opp-body">
      {video && <Still url={frame(focusMs)} label={`Frame at ${clock(focusMs)}`} />}
      <RangeTrack durationS={durationS} start={start} end={end} disabled={busy}
        onFocusHandle={setFocus}
        onChange={(key, value) => { setFocus(key); set(key, String(value)); }}>
        {video && <div className="opp-strip" aria-hidden="true">
          {strip.map((time) => <Still key={time} url={frame(time)} label="" />)}
        </div>}
      </RangeTrack>
      <p className="tool-note opp-times">
        <span className="mono">{clock(start * 1000)} – {clock(end * 1000)}</span>
        <span>{selected} s of {clock(info.duration_ms)} kept</span>
      </p>
      {payload.file_count > 1 && <p className="tool-note">Previewing the first file. The same times apply to all {payload.file_count} files.</p>}
    </div>
  </SettingsGroup>;
}

/** Two-handle timeline in whole seconds; handles are keyboard sliders. */
function RangeTrack({ durationS, start, end, disabled, onChange, onFocusHandle, children }: {
  durationS: number; start: number; end: number; disabled: boolean;
  onChange: (key: "start" | "end", value: number) => void;
  onFocusHandle: (key: "start" | "end") => void;
  children?: ReactNode;
}) {
  const track = useRef<HTMLDivElement>(null);
  const dragging = useRef<"start" | "end" | null>(null);
  const pct = (seconds: number) => `${(seconds / durationS) * 100}%`;

  const secondsAt = (clientX: number) => {
    const rect = track.current!.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    return Math.round(ratio * durationS);
  };
  const move = (key: "start" | "end", value: number) => {
    const next = key === "start" ? Math.min(Math.max(0, value), end - 1) : Math.max(Math.min(durationS, value), start + 1);
    if (next !== (key === "start" ? start : end)) onChange(key, next);
  };

  const down = (event: PointerEvent<HTMLDivElement>) => {
    if (disabled || event.button !== 0) return;
    const at = secondsAt(event.clientX);
    const key = Math.abs(at - start) <= Math.abs(at - end) ? "start" : "end";
    dragging.current = key;
    event.currentTarget.setPointerCapture(event.pointerId);
    onFocusHandle(key);
    move(key, at);
    event.preventDefault();
  };
  const drag = (event: PointerEvent<HTMLDivElement>) => {
    if (dragging.current) move(dragging.current, secondsAt(event.clientX));
  };
  const up = () => { dragging.current = null; };

  const keys = (key: "start" | "end") => (event: KeyboardEvent<HTMLDivElement>) => {
    const value = key === "start" ? start : end;
    const step = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1, PageDown: -10, PageUp: 10 }[event.key];
    if (step !== undefined) move(key, value + step);
    else if (event.key === "Home") move(key, 0);
    else if (event.key === "End") move(key, durationS);
    else return;
    event.preventDefault();
  };

  const handle = (key: "start" | "end", value: number, label: string) =>
    <div className="opp-handle" role="slider" tabIndex={disabled ? -1 : 0} aria-label={label} aria-disabled={disabled || undefined}
      aria-valuemin={key === "start" ? 0 : start + 1} aria-valuemax={key === "start" ? end - 1 : durationS} aria-valuenow={value}
      aria-valuetext={clock(value * 1000)} data-key={key} style={{ left: pct(value) }}
      onFocus={() => onFocusHandle(key)} onKeyDown={keys(key)} />;

  return <div className="opp-track" ref={track} data-disabled={disabled || undefined}
    onPointerDown={down} onPointerMove={drag} onPointerUp={up} onPointerCancel={up}>
    {children}
    <span className="opp-outside" style={{ left: 0, width: pct(start) }} />
    <span className="opp-outside" style={{ left: pct(end), right: 0 }} />
    <span className="opp-range" style={{ left: pct(start), width: pct(end - start) }} />
    {handle("start", start, "Trim start")}
    {handle("end", end, "Trim end")}
  </div>;
}

// ---------------------------------------------------------------------------
// Extract Frames
// ---------------------------------------------------------------------------

/** Timestamps FFmpeg's fps filter emits for this interval, capped like the engine. */
function frameTimes(durationMs: number, intervalMs: number, maxFrames: number) {
  const limit = maxFrames === 0 ? DEFAULT_FRAMES : Math.min(maxFrames, MAX_FRAMES);
  const count = Math.max(1, Math.min(limit, Math.floor(durationMs / intervalMs) + 1));
  return Array.from({ length: count }, (_, i) => Math.min(i * intervalMs, Math.max(0, durationMs - 100)));
}

function FramesPreview({ payload, draft }: { payload: OperationPayload; draft: Draft }) {
  const { info, failed } = useMediaInfo(payload.session);
  const interval = useSettled(whole(draft, "interval"));
  const max = useSettled(whole(draft, "max"));
  const times = useMemo(() => info && interval && interval > 0 && max !== null
    ? frameTimes(info.duration_ms, interval, max) : [], [info, interval, max]);
  const shown = useMemo(() => times.slice(0, MAX_FRAME_PREVIEWS), [times]);
  const frame = useFrames(payload.session, shown, info?.has_video === true);

  if (failed) return <SettingsGroup title="Preview"><p className="tool-note opp-body">This video can’t be previewed. Its frames can still be extracted.</p></SettingsGroup>;
  if (!info) return <SettingsGroup title="Preview"><p className="tool-note opp-body" role="status">Reading the video…</p></SettingsGroup>;
  return <SettingsGroup title="Preview">
    <div className="opp-body">
      <p className="tool-note" role="status">
        {times.length ? `About ${times.length} ${times.length === 1 ? "frame" : "frames"} from a ${clock(info.duration_ms)} video` : "Enter an interval to preview the frames."}
        {payload.file_count > 1 && ` Previewing the first of ${payload.file_count} videos.`}
      </p>
      {shown.length > 0 && <div className="opp-grid">
        {shown.map((time) => <figure className="opp-tile" key={time}>
          <Still url={frame(time)} label={`Frame at ${clock(time)}`} />
          <figcaption className="opp-caption mono">{clock(time)}</figcaption>
        </figure>)}
      </div>}
      {times.length > shown.length && <p className="tool-note">Showing the first {shown.length}.</p>}
    </div>
  </SettingsGroup>;
}
