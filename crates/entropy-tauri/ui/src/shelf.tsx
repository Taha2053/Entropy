import { useEffect, useRef, useState, useSyncExternalStore, type PointerEvent as ReactPointerEvent } from "react";
import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { CircleAlert, Inbox, PanelRight, Pin as PinIcon, Trash2, X } from "lucide-react";
import { ConfirmPopover, IconButton, TitleBar, WindowFrame } from "@/components/ui";
import { ShelfIcon } from "./shelf-icons";
import { thumbnails, type Thumb } from "./shelf-thumbs";
import { useAppearance } from "./hooks/useTheme";
import { api, errorMessage } from "./lib/api";
import type { Settings } from "./lib/types";
import "./styles/app.css";
import "./styles/shelf.css";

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

function shelfError(reason: unknown, fallback: string) {
  console.error("File Shelf:", reason);
  const message = errorMessage(reason);
  if (/^The shelf holds at most \d+ items/.test(message)) return "The shelf is full. Remove some items and try again.";
  if (/^drop contains too many paths/.test(message)) return "Too many files were dropped at once. Try a smaller selection.";
  if (/^path is missing/.test(message)) return "A file or folder is missing or is not a supported local item.";
  if (/^(Only local files and folders|URI is not an absolute local file URI)/.test(message)) return "Only local files and folders can be added to the shelf.";
  if (message === "That item is no longer on the shelf") return "That item is no longer on the shelf.";
  if (message === "The shelf is empty") return "The shelf is empty.";
  if (message === "The shelf is not open") return "The shelf is not open.";
  if (message === "Edge pinning requires X11") return "Edge pinning is only available on X11.";
  if (message === "A shelf path is too long to drag") return "One of the file paths is too long to drag.";
  if (message === "The shelf is too large to drag at once") return "Drag fewer files at a time.";
  return fallback;
}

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
      if (errorMessage(reason) !== DRAG_BUSY) onError(shelfError(reason, "Could not drag files from the shelf."));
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
      <IconButton label={`Remove ${item.name} from shelf`} icon={<X strokeWidth={1.5} />} onClick={() => onRemove(item.id)} />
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
      listen<string>("shelf:notice", (event) => mounted && setNotice(shelfError(event.payload, "Could not add those files to the shelf."))),
      listen<boolean>("shelf:drop-hover", (event) => mounted && setDropping(event.payload)),
    ];
    void Promise.all(subscriptions)
      .then(() => Promise.all([api.getSettings(), invoke<ShelfPayload>("shelf_state")] as const))
      .then(([saved, loaded]) => {
        if (!mounted) return;
        setSettings((current) => current ?? saved);
        apply(loaded);
      })
      .catch((reason) => mounted && setNotice(shelfError(reason, "The shelf could not load.")));
    return () => {
      mounted = false;
      for (const subscription of subscriptions) void subscription.then((off) => off(), () => {});
    };
  }, []);

  // Tell the native shelf which revision is rendered with the theme applied.
  // It reveals the hidden window only after this, never on a timer or frame.
  const ready = payload !== null && settings !== null;
  const revision = payload?.revision;
  useEffect(() => {
    if (ready && revision !== undefined) {
      invoke("shelf_rendered", { revision }).catch((reason) => setNotice(shelfError(reason, "The shelf could not open.")));
    }
  }, [ready, revision]);

  const count = payload?.items.length ?? 0;
  const remove = (id: string) => invoke("shelf_remove", { id }).catch((reason) => setNotice(shelfError(reason, "Could not remove that item from the shelf.")));
  const clear = () => invoke("shelf_clear").catch((reason) => setNotice(shelfError(reason, "Could not clear the shelf.")));
  const cyclePin = () => {
    setPinNotice(null);
    invoke("shelf_cycle_pin").catch((reason) => setPinNotice(shelfError(reason, "Could not pin the shelf to the screen edge.")));
  };
  const shown = pinNotice ?? notice;

  return (
    <WindowFrame>
      {settings && <Appearance settings={settings} />}
      <div
        className="shelf"
        data-drop={dropping}
        onPointerDownCapture={() => {
          setNotice(null);
          // The window never takes focus on its own; the first click allows it.
          void invoke("shelf_interact").catch((reason) => setNotice(shelfError(reason, "The shelf could not receive focus.")));
        }}
      >
        <TitleBar
          title={<h1>{count === 0 ? "Shelf" : `Shelf (${count})`}</h1>}
          maximizable={false}
          minimizable={false}
          actions={
            <div className="shelf-tools" role="group" aria-label="Shelf actions">
              {payload?.pin_available && (
                <IconButton
                  label={PIN_TITLE[payload.pin]}
                  icon={<PinIcon strokeWidth={1.5} />}
                  aria-pressed={payload.pin !== "none"}
                  onClick={cyclePin}
                />
              )}
              <IconButton
                label="Drag all shelf items"
                icon={<PanelRight strokeWidth={1.5} />}
                disabled={count === 0}
                onPointerDown={(event) => startDragGesture(event, { kind: "all" }, setNotice)}
              />
              <ConfirmPopover
                trigger={<IconButton label="Clear shelf" title="Clear shelf" tooltip={false} icon={<Trash2 strokeWidth={1.5} />} />}
                title="Clear Shelf"
                body="Remove all files from the shelf?"
                confirmLabel="Clear"
                destructive
                disabled={count === 0}
                onConfirm={clear}
              />
            </div>
          }
        />
        <main className="shelf-scroll">
          {shown && <p className="shelf-notice" role="alert"><CircleAlert strokeWidth={1.5} aria-hidden="true" />{shown}</p>}
          {!ready ? (
            !shown && <p className="shelf-empty" role="status">Loading shelf…</p>
          ) : count === 0 ? (
            <div className="shelf-empty">
              <Inbox strokeWidth={1.5} aria-hidden="true" />
              <h2>Shelf is empty</h2>
              <p>Drop files here or use Add to Shelf on the wheel.</p>
            </div>
          ) : (
            <ul className="shelf-list">
              {payload.items.map((item) => (
                <Row key={item.id} item={item} onRemove={remove} onError={setNotice} />
              ))}
            </ul>
          )}
        </main>
      </div>
    </WindowFrame>
  );
}

installChromeGuards();
createRoot(document.getElementById("root")!).render(<ShelfApp />);
