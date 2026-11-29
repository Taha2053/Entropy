import { useEffect, type RefObject } from "react";
import { invoke } from "@tauri-apps/api/core";

/** Typed intent only: the native session owns hit-testing, selection and which action runs. */
export type StandaloneInput =
  | { kind: "ready" }
  | { kind: "move"; x: number; y: number }
  | { kind: "release"; x: number; y: number }
  | { kind: "next" }
  | { kind: "previous" }
  | { kind: "activate" }
  | { kind: "cancel" }
  | { kind: "digit"; value: number }
  | { kind: "modifier"; modifier: "shift" | "control" | "alt" }
  | { kind: "category"; category: string };

export function sendStandaloneInput(token: string, input: StandaloneInput): Promise<void> {
  return invoke<void>("wheel_standalone_input", { token, input }).catch((error) => {
    // A session that already ended rejects late input by design.
    console.debug("wheel input rejected", error);
  });
}

function keyIntent(event: KeyboardEvent, rtl: boolean): StandaloneInput | null {
  if (event.metaKey) return null;
  switch (event.key) {
    case "Escape":
      return { kind: "cancel" };
    case "Enter":
      return { kind: "activate" };
    case "ArrowDown":
      return { kind: "next" };
    case "ArrowUp":
      return { kind: "previous" };
    case "ArrowRight":
      return { kind: rtl ? "previous" : "next" };
    case "ArrowLeft":
      return { kind: rtl ? "next" : "previous" };
    case "Shift":
      return { kind: "modifier", modifier: "shift" };
    case "Control":
      return { kind: "modifier", modifier: "control" };
    case "Alt":
      return { kind: "modifier", modifier: "alt" };
    default:
      return /^[0-9]$/.test(event.key) ? { kind: "digit", value: Number(event.key) } : null;
  }
}

/**
 * Pointer, keyboard and focus input for an explicitly launched wheel.
 *
 * Idle when `token` is null (native hold and drag sessions). Nothing here runs a frame
 * loop: a pointer move is coalesced into at most one message per animation frame, and
 * the frame is only requested while a move is pending.
 */
export function useStandaloneWheel(token: string | null, root: RefObject<HTMLElement | null>) {
  useEffect(() => {
    if (!token) return;
    const send = (input: StandaloneInput) => void sendStandaloneInput(token, input);
    const inPills = (target: EventTarget | null) =>
      target instanceof Element && target.closest(".wheel-pills") !== null;
    const rtl = getComputedStyle(document.body).direction === "rtl";

    root.current?.focus({ preventScroll: true });
    // Like the GTK overlay, only a window that was active can lose focus and cancel.
    let hadFocus = document.hasFocus();
    let pressed = false;
    let pending: { x: number; y: number } | null = null;
    let frame = 0;
    let capture: { element: HTMLElement; id: number } | null = null;
    const releaseCapture = () => {
      if (capture?.element.hasPointerCapture(capture.id)) {
        capture.element.releasePointerCapture(capture.id);
      }
      capture = null;
    };

    const flushMove = () => {
      frame = 0;
      if (!pending) return;
      const { x, y } = pending;
      pending = null;
      send({ kind: "move", x, y });
    };
    const dropPendingMove = () => {
      pending = null;
      if (frame) cancelAnimationFrame(frame);
      frame = 0;
    };

    const onMove = (event: PointerEvent) => {
      if (inPills(event.target)) return;
      pending = { x: event.clientX, y: event.clientY };
      if (!frame) frame = requestAnimationFrame(flushMove);
    };
    const onDown = (event: PointerEvent) => {
      pressed = event.button === 0 && !inPills(event.target);
      const element = root.current;
      if (pressed && element) {
        element.setPointerCapture(event.pointerId);
        capture = { element, id: event.pointerId };
      }
    };
    const onUp = (event: PointerEvent) => {
      // Only a press that began on the wheel can commit, like a GTK click gesture.
      const commit = pressed && event.button === 0 && !inPills(event.target);
      pressed = false;
      releaseCapture();
      if (!commit) return;
      dropPendingMove();
      send({ kind: "release", x: event.clientX, y: event.clientY });
    };
    const onCancel = () => {
      pressed = false;
      releaseCapture();
    };
    const onKey = (event: KeyboardEvent) => {
      const intent = keyIntent(event, rtl);
      if (!intent) return;
      // Handled here so the glass wheel's own key handling never diverges from the native selection.
      event.preventDefault();
      event.stopPropagation();
      // Native tokens consume terminal input once. WebKit can retain a key's
      // repeat flag across hides when its key-up lands in another window.
      send(intent);
    };
    const onFocus = () => {
      hadFocus = true;
    };
    const onBlur = () => {
      pressed = false;
      if (hadFocus) send({ kind: "cancel" });
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerdown", onDown);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("focus", onFocus);
    window.addEventListener("blur", onBlur);
    send({ kind: "ready" });
    return () => {
      dropPendingMove();
      releaseCapture();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerdown", onDown);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("blur", onBlur);
    };
  }, [token, root]);
}
