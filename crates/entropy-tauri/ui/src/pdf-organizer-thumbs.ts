import { invoke } from "@tauri-apps/api/core";
import { errorMessage } from "./lib/api";
import { THUMBNAIL_BUSY, THUMBNAIL_STALE } from "./pdf-organizer-types";

/** Previews in flight at once; the native queue accepts 32, so this never fills it. */
const IN_FLIGHT = 6;
/** Decoded previews kept in the renderer; older ones are re-requested from the native cache. */
const MAX_PREVIEWS = 256;
/** Match the native encoded-preview cache budget, including ancillary chunks. */
const MAX_PREVIEW_BYTES = 128 * 1024 * 1024;
/** Wait before asking again after the native queue pushed back. */
const RETRY_MS = 120;
/** Previews start loading this far outside the visible area. */
const LOOKAHEAD = "300px 0px";

/** `useSyncExternalStore` snapshot meaning "no preview, loading failed". */
export const FAILED = "!";

export const thumbKey = (id: number, rotation: number) => `${id}:${rotation}`;

type Wanted = { id: number; rotation: number };
type Listener = () => void;

/**
 * Lazy page previews. Cards ask for a preview only while visible; requests are
 * limited, dropped again when the card scrolls away before it was sent, and the
 * resulting PNGs (already validated natively) live as blob URLs in a bounded LRU.
 */
class ThumbnailStore {
  private session = "";
  private paused = false;
  private readonly urls = new Map<string, { url: string; bytes: number }>();
  private previewBytes = 0;
  private readonly failures = new Map<string, string>();
  private readonly wanted = new Map<string, Wanted>();
  private readonly inflight = new Set<string>();
  /** Keys a visible card currently wants; a retry only happens while this holds. */
  private readonly interest = new Set<string>();
  private readonly listeners = new Map<string, Set<Listener>>();

  configure(session: string) {
    this.session = session;
  }

  /** Previews pause while an import or export owns the model. */
  setPaused(paused: boolean) {
    this.paused = paused;
    if (!paused) this.drain();
  }

  subscribe(key: string, listener: Listener) {
    let set = this.listeners.get(key);
    if (!set) this.listeners.set(key, (set = new Set()));
    const own = set;
    own.add(listener);
    return () => {
      own.delete(listener);
      if (own.size === 0 && this.listeners.get(key) === own) this.listeners.delete(key);
    };
  }

  /** Blob URL, `FAILED`, or "" while nothing is known yet. */
  snapshot(key: string): string {
    const url = this.urls.get(key);
    if (url !== undefined) return url.url;
    return this.failures.has(key) ? FAILED : "";
  }

  failure(key: string): string | undefined {
    return this.failures.get(key);
  }

  want(key: string, id: number, rotation: number) {
    this.interest.add(key);
    const url = this.urls.get(key);
    if (url !== undefined) {
      // Refresh recency.
      this.urls.delete(key);
      this.urls.set(key, url);
      return;
    }
    if (this.failures.has(key) || this.inflight.has(key) || this.wanted.has(key)) return;
    this.wanted.set(key, { id, rotation });
    this.drain();
  }

  unwant(key: string) {
    this.interest.delete(key);
    this.wanted.delete(key);
  }

  private drain() {
    while (!this.paused && this.session && this.inflight.size < IN_FLIGHT) {
      const next = this.wanted.entries().next();
      if (next.done) return;
      const [key, { id, rotation }] = next.value;
      this.wanted.delete(key);
      this.inflight.add(key);
      void this.fetch(key, id, rotation);
    }
  }

  private async fetch(key: string, id: number, rotation: number) {
    try {
      const bytes = await invoke<ArrayBuffer>("pdf_organizer_thumbnail", { session: this.session, page: id, rotation });
      this.store(key, URL.createObjectURL(new Blob([bytes], { type: "image/png" })), bytes.byteLength);
    } catch (reason) {
      const message = errorMessage(reason);
      if (message === THUMBNAIL_BUSY) {
        window.setTimeout(() => {
          // Only retry while a visible card still wants this page.
          if (this.interest.has(key)) this.want(key, id, rotation);
        }, RETRY_MS);
      } else if (message !== THUMBNAIL_STALE) {
        this.failures.set(key, message);
      }
    } finally {
      this.inflight.delete(key);
      this.notify(key);
      this.drain();
    }
  }

  private store(key: string, url: string, bytes: number) {
    const previous = this.urls.get(key);
    if (previous) {
      URL.revokeObjectURL(previous.url);
      this.previewBytes -= previous.bytes;
      this.urls.delete(key);
    }
    while (this.urls.size >= MAX_PREVIEWS || this.previewBytes + bytes > MAX_PREVIEW_BYTES) {
      let oldest: string | undefined;
      for (const candidate of this.urls.keys()) {
        if (!this.interest.has(candidate)) {
          oldest = candidate;
          break;
        }
      }
      // Evicting visible cards makes their effects request them again forever.
      // Fail this preview explicitly if the active working set fills the budget.
      if (oldest === undefined) {
        URL.revokeObjectURL(url);
        this.failures.set(key, "The visible previews fill the preview cache budget");
        return;
      }
      const entry = this.urls.get(oldest)!;
      URL.revokeObjectURL(entry.url);
      this.previewBytes -= entry.bytes;
      this.urls.delete(oldest);
      this.notify(oldest);
    }
    this.urls.set(key, { url, bytes });
    this.previewBytes += bytes;
  }

  private notify(key: string) {
    this.listeners.get(key)?.forEach((listener) => listener());
  }
}

export const thumbnails = new ThumbnailStore();

type Visible = (visible: boolean) => void;
const watchers = new WeakMap<Element, Visible>();
let observer: IntersectionObserver | undefined;

/** One shared observer reports whether a card is within the lookahead of the viewport. */
export function observeVisible(element: Element, onChange: Visible) {
  observer ??= new IntersectionObserver(
    (entries) => {
      for (const entry of entries) watchers.get(entry.target)?.(entry.isIntersecting);
    },
    { rootMargin: LOOKAHEAD },
  );
  watchers.set(element, onChange);
  observer.observe(element);
  return () => {
    observer?.unobserve(element);
    watchers.delete(element);
  };
}
