import { useEffect, useRef, useState, useSyncExternalStore, type PointerEvent as ReactPointerEvent } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ShelfIcon } from "./shelf-icons";
import { thumbnails, type Thumb } from "./shelf-thumbs";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import "./styles/app.css";
import "./shelf.css";

/** Mirrors `ShelfPayload` in floating_shelf.rs. Rows are named by opaque id; no path is ever present. */
type ShelfItem = {
  id: string;
  name: string;
  tooltip: string;
  detail: string;
  icon: string;
  is_dir: boolean;
  thumbnail: boolean;
};
type Pin = "none" | "left" | "right";
type ShelfPayload = {
  revision: number;
  items: ShelfItem[];
  max: number;
  pin: Pin;
  pin_available: boolean;
};
type DragTarget = { kind: "item"; id: string } | { kind: "all" };

/** GTK's default `gtk-dnd-drag-threshold`: a press that moves this far becomes a native drag. */
const DRAG_THRESHOLD_PX = 8;
/** `shelf_begin_drag` rejection while a drag is already running. */
const DRAG_BUSY = "shelf-drag-busy";
/** Previews start loading this far outside the visible area. */
const LOOKAHEAD = "120px 0px";
/** Characters of a name kept visible after the middle ellipsis (the extension). */
const NAME_TAIL = 8;

const PIN_TITLE: Record<Pin, string> = {
  none: "Pin to screen edge",
  left: "Pinned left — click to pin right",
  right: "Pinned right — click to unpin",
};

function Appearance({ settings }: { settings: Settings }) {
  useAppearance(settings);
  return null;
}

/**
 * Press and move on `event.currentTarget` to start a real OS file drag. The
 * renderer only names the row (or all rows); the native shelf owns the paths,
 * rechecks them and offers Copy only.
 */
function startDragGesture(event: ReactPointerEvent<HTMLElement>, target: DragTarget, onError: (message: string) => void) {
  if (event.button !== 0 || !event.isPrimary) return;
  const element = event.currentTarget;
  const { pointerId, clientX, clientY } = event;
  element.setPointerCapture(pointerId);
  const finish = () => {
    element.removeEventListener("pointermove", move);
    element.removeEventListener("pointerup", finish);
    element.removeEventListener("pointercancel", finish);
    element.removeEventListener("lostpointercapture", finish);
    if (element.hasPointerCapture(pointerId)) element.releasePointerCapture(pointerId);
  };
  const move = (moved: PointerEvent) => {
    if (Math.hypot(moved.clientX - clientX, moved.clientY - clientY) < DRAG_THRESHOLD_PX) return;
    finish();
    invoke("shelf_begin_drag", { target }).catch((reason) => {
      const message = errorMessage(reason);
      if (message !== DRAG_BUSY) onError(message);
    });
  };
  element.addEventListener("pointermove", move);
  element.addEventListener("pointerup", finish);
  element.addEventListener("pointercancel", finish);
  element.addEventListener("lostpointercapture", finish);
}

function ThumbCanvas({ thumb }: { thumb: Thumb }) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const canvas = ref.current;
    const context = canvas?.getContext("2d");
    if (!canvas || !context) return;
    canvas.width = thumb.width;
    canvas.height = thumb.height;
    context.putImageData(new ImageData(thumb.pixels, thumb.width, thumb.height), 0, 0);
  }, [thumb]);
  return <canvas ref={ref} className="shelf-thumb" />;
}

function Tile({ item }: { item: ShelfItem }) {
  const ref = useRef<HTMLSpanElement>(null);
  const thumb = useSyncExternalStore(
    (listener) => thumbnails.subscribe(item.id, listener),
    () => thumbnails.get(item.id),
  );
  useEffect(() => {
    const node = ref.current;
    if (!item.thumbnail || !node) return;
    const observer = new IntersectionObserver(
      ([entry]) => (entry.isIntersecting ? thumbnails.request(item.id) : thumbnails.cancel(item.id)),
      { rootMargin: LOOKAHEAD },
    );
    observer.observe(node);
    return () => {
      observer.disconnect();
      thumbnails.cancel(item.id);
    };
  }, [item.id, item.thumbnail]);
  return (
    <span ref={ref} className="shelf-tile">
      {thumb ? <ThumbCanvas thumb={thumb} /> : <ShelfIcon name={item.icon} />}
    </span>
  );
}

/** Name with the ellipsis in the middle so the extension stays readable. */
function MiddleEllipsis({ text }: { text: string }) {
  const split = Math.max(0, text.length - NAME_TAIL);
  return (
    <span className="shelf-name">
      <span className="head">{text.slice(0, split)}</span>
      <span className="tail">{text.slice(split)}</span>
    </span>
  );
}

function Row({ item, onRemove, onError }: { item: ShelfItem; onRemove: (id: string) => void; onError: (message: string) => void }) {
  return (
    <li
      className="shelf-row"
      title={item.tooltip}
      onPointerDown={(event) => {
        if ((event.target as Element).closest("button")) return;
        startDragGesture(event, { kind: "item", id: item.id }, onError);
      }}
    >
      <Tile item={item} />
      <span className="shelf-text">
        <MiddleEllipsis text={item.name} />
        <span className="shelf-detail">{item.detail}</span>
      </span>
      <button type="button" className="shelf-btn" title="Remove from shelf" aria-label={`Remove ${item.name} from shelf`} onClick={() => onRemove(item.id)}>
        <ShelfIcon name="close-symbolic" />
      </button>
    </li>
  );
}

function ShelfApp() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [payload, setPayload] = useState<ShelfPayload | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [pinNotice, setPinNotice] = useState<string | null>(null);
  const [dropping, setDropping] = useState(false);

  useEffect(() => {
    let mounted = true;
    const apply = (next: ShelfPayload) => {
      thumbnails.retain(new Set(next.items.map((item) => item.id)));
      setPayload((current) => (current && current.revision > next.revision ? current : next));
    };
    const subscriptions = [
      listen<Settings>("settings:changed", (event) => setSettings(event.payload)),
      listen<ShelfPayload>("shelf:items", (event) => mounted && apply(event.payload)),
      listen<string>("shelf:notice", (event) => mounted && setNotice(event.payload)),
      listen<boolean>("shelf:drop-hover", (event) => mounted && setDropping(event.payload)),
    ];
    void Promise.all(subscriptions)
      .then(() => Promise.all([api.getSettings(), invoke<ShelfPayload>("shelf_state")] as const))
      .then(([saved, loaded]) => {
        if (!mounted) return;
        setSettings((current) => current ?? saved);
        apply(loaded);
      })
      .catch((reason) => mounted && setNotice(errorMessage(reason)));
    return () => {
      mounted = false;
      for (const subscription of subscriptions) void subscription.then((off) => off());
    };
  }, []);

  // Tell the native shelf which revision is rendered with the theme applied.
  // It reveals the hidden window only after this, never on a timer or frame.
  const ready = payload !== null && settings !== null;
  const revision = payload?.revision;
  useEffect(() => {
    if (ready && revision !== undefined) {
      invoke("shelf_rendered", { revision }).catch((reason) => setNotice(errorMessage(reason)));
    }
  }, [ready, revision]);

  if (!payload || !settings) {
    return notice ? (
      <p className="shelf-notice" role="alert">
        {notice}
      </p>
    ) : null;
  }

  const count = payload.items.length;
  const remove = (id: string) => invoke("shelf_remove", { id }).catch((reason) => setNotice(errorMessage(reason)));
  const clear = () => invoke("shelf_clear").catch((reason) => setNotice(errorMessage(reason)));
  const cyclePin = () => {
    setPinNotice(null);
    invoke("shelf_cycle_pin").catch((reason) => setPinNotice(`Could not pin shelf: ${errorMessage(reason)}`));
  };
  const shown = pinNotice ?? notice;

  return (
    <>
      <Appearance settings={settings} />
      <div
        className="shelf"
        data-drop={dropping}
        onPointerDownCapture={() => {
          setNotice(null);
          // The window never takes focus on its own; the first click allows it.
          void invoke("shelf_interact").catch(() => {});
        }}
      >
        <header className="shelf-head">
          <button
            type="button"
            className="shelf-btn"
            title="Drag all items from this button"
            aria-label="Drag all shelf items"
            disabled={count === 0}
            onPointerDown={(event) => startDragGesture(event, { kind: "all" }, setNotice)}
          >
            <ShelfIcon name="shelf-symbolic" />
          </button>
          <h1 className="shelf-title">{count === 0 ? "Shelf (empty)" : `Shelf (${count})`}</h1>
          <span className="shelf-tools">
            <button type="button" className="shelf-btn" title="Clear all items" aria-label="Clear shelf" disabled={count === 0} onClick={clear}>
              <ShelfIcon name="trash-symbolic" />
            </button>
            {payload.pin_available && (
              <button
                type="button"
                className="shelf-btn"
                title={pinNotice ?? PIN_TITLE[payload.pin]}
                aria-label="Pin shelf to screen edge"
                aria-pressed={payload.pin !== "none"}
                onClick={cyclePin}
              >
                <ShelfIcon name="pin-symbolic" />
              </button>
            )}
          </span>
        </header>
        {shown && (
          <p className="shelf-notice" role="alert">
            {shown}
          </p>
        )}
        <div className="shelf-scroll">
          {count === 0 ? (
            <p className="shelf-empty">Drop files here</p>
          ) : (
            <ul className="shelf-list">
              {payload.items.map((item) => (
                <Row key={item.id} item={item} onRemove={remove} onError={setNotice} />
              ))}
            </ul>
          )}
        </div>
      </div>
    </>
  );
}

createRoot(document.getElementById("root")!).render(<ShelfApp />);
