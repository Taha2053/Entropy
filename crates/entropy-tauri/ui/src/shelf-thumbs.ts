import { invoke } from "@tauri-apps/api/core";

/** Decoded RGBA preview, at most twice the tile edge. */
export type Thumb = { width: number; height: number; pixels: Uint8ClampedArray<ArrayBuffer> };

/** `shelf_thumbnail` rejection: too many decodes at once; ask again shortly. */
const BUSY = "shelf-thumbnail-busy";
/** Decodes in flight at once; the native side allows four. */
const IN_FLIGHT = 3;
/** Wait before asking again after the native side pushed back. */
const RETRY_MS = 120;

type Listener = () => void;

/** Native layout: `width: u32 LE, height: u32 LE, RGBA bytes`; validated before use. */
function parse(buffer: ArrayBuffer): Thumb | null {
  if (buffer.byteLength < 8) return null;
  const view = new DataView(buffer);
  const width = view.getUint32(0, true);
  const height = view.getUint32(4, true);
  if (width === 0 || height === 0 || buffer.byteLength !== 8 + width * height * 4) return null;
  return { width, height, pixels: new Uint8ClampedArray(buffer, 8, width * height * 4) };
}

/**
 * Lazy row previews. A row asks only while it is visible; requests are limited,
 * dropped again when the row scrolls away before it was sent, and the decoded
 * pixels live only for rows still on the shelf. `null` means "keep the icon".
 */
class ThumbnailStore {
  private readonly done = new Map<string, Thumb | null>();
  private readonly queue: string[] = [];
  private readonly inflight = new Set<string>();
  private readonly listeners = new Map<string, Set<Listener>>();

  get = (id: string): Thumb | null | undefined => this.done.get(id);

  subscribe = (id: string, listener: Listener) => {
    let set = this.listeners.get(id);
    if (!set) this.listeners.set(id, (set = new Set()));
    set.add(listener);
    return () => {
      set.delete(listener);
      if (set.size === 0) this.listeners.delete(id);
    };
  };

  request(id: string) {
    if (this.done.has(id) || this.inflight.has(id) || this.queue.includes(id)) return;
    this.queue.push(id);
    this.drain();
  }

  cancel(id: string) {
    const index = this.queue.indexOf(id);
    if (index >= 0) this.queue.splice(index, 1);
  }

  /** Forget previews of rows that left the shelf. */
  retain(ids: Set<string>) {
    for (const id of this.done.keys()) if (!ids.has(id)) this.done.delete(id);
    for (let index = this.queue.length - 1; index >= 0; index -= 1) {
      if (!ids.has(this.queue[index])) this.queue.splice(index, 1);
    }
  }

  private finish(id: string, thumb: Thumb | null) {
    this.inflight.delete(id);
    this.done.set(id, thumb);
    this.listeners.get(id)?.forEach((listener) => listener());
    this.drain();
  }

  private drain() {
    while (this.inflight.size < IN_FLIGHT && this.queue.length > 0) {
      const id = this.queue.shift()!;
      this.inflight.add(id);
      invoke<ArrayBuffer>("shelf_thumbnail", { id }).then(
        (buffer) => this.finish(id, parse(buffer)),
        (reason) => {
          if (reason === BUSY) {
            this.inflight.delete(id);
            this.queue.unshift(id);
            setTimeout(() => this.drain(), RETRY_MS);
          } else {
            this.finish(id, null);
          }
        },
      );
    }
  }
}

export const thumbnails = new ThumbnailStore();
