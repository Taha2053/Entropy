import { cloneElement, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { ButtonHTMLAttributes, HTMLAttributes, ReactElement, ReactNode, RefObject } from "react";
import { createPortal } from "react-dom";
import { clamp, num, reducedMotion } from "@/lib/glassLoop";
import { cn } from "@/lib/utils";
import { Button } from "./Buttons";

export interface PopoverProps extends HTMLAttributes<HTMLDivElement> {
  anchorRef: RefObject<HTMLElement | null>;
  open: boolean;
  onClose: () => void;
  align?: "start" | "center" | "end";
  matchWidth?: boolean;
  autoFocus?: boolean;
}

export function Popover({ anchorRef, open, onClose, align = "end", matchWidth = false, autoFocus = false, className, children, ...props }: PopoverProps) {
  const layer = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  useLayoutEffect(() => { close.current = onClose; }, [onClose]);

  const [present, setPresent] = useState(open);
  useLayoutEffect(() => {
    if (open) { setPresent(true); return; }
    if (!present || !layer.current) return;
    if (reducedMotion()) { setPresent(false); return; }
    const timeout = window.setTimeout(() => setPresent(false), num(layer.current, "--motion-pop-out"));
    return () => window.clearTimeout(timeout);
  }, [open, present]);

  useLayoutEffect(() => {
    const anchor = anchorRef.current;
    const el = layer.current;
    if (!open || !anchor || !el) return;
    const gap = num(el, "--popover-gap");
    const gutter = num(el, "--popover-gutter");
    const position = () => {
      const box = anchor.getBoundingClientRect();
      const width = document.documentElement.clientWidth;
      const height = document.documentElement.clientHeight;
      el.style.minWidth = matchWidth ? `${Math.min(box.width, width - 2 * gutter)}px` : "";
      const below = height - box.bottom - gap - gutter;
      const above = box.top - gap - gutter;
      const flip = (el.lastElementChild?.scrollHeight ?? 0) > below && above > below;
      el.style.maxHeight = `${Math.max(0, flip ? above : below)}px`;
      const w = el.offsetWidth;
      const x = align === "start" ? box.left : align === "end" ? box.right - w : box.left + (box.width - w) / 2;
      const left = clamp(x, gutter, Math.max(gutter, width - w - gutter));
      el.style.left = `${left}px`;
      el.style.top = `${flip ? box.top - gap - el.offsetHeight : box.bottom + gap}px`;
      el.style.setProperty("--popover-arrow-x", `${clamp(box.left + box.width / 2 - left, gap, w - gap)}px`);
      el.dataset.side = flip ? "above" : "below";
    };
    position();
    if (autoFocus) (el.querySelector<HTMLElement>("[data-autofocus], button:not(:disabled), input:not(:disabled), [tabindex='0']") ?? el).focus({ preventScroll: true });
    const observer = new ResizeObserver(position);
    observer.observe(anchor);
    observer.observe(el);
    window.addEventListener("resize", position);
    document.addEventListener("scroll", position, true);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", position);
      document.removeEventListener("scroll", position, true);
    };
  }, [align, anchorRef, autoFocus, matchWidth, open]);

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      const target = event.target;
      if (target instanceof Node && !layer.current?.contains(target) && !anchorRef.current?.contains(target)) close.current();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      const active = document.activeElement;
      if (active && (layer.current?.contains(active) || anchorRef.current?.contains(active))) {
        event.preventDefault();
        const anchor = anchorRef.current;
        (anchor?.matches("button, [tabindex]") ? anchor : anchor?.querySelector<HTMLElement>("button, [tabindex]"))?.focus({ preventScroll: true });
      }
      close.current();
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("keydown", escape);
    };
  }, [anchorRef, open]);

  if (!open && !present) return null;
  return createPortal(<div ref={layer} tabIndex={-1} inert={!open} data-state={open ? "open" : "closed"} className={cn("ctl-popover", className)}>
    <div aria-hidden="true" className="ctl-popover-arrow" />
    <div {...props} className="ctl-popover-content">{children}</div>
  </div>, document.body);
}

export interface ConfirmPopoverProps {
  trigger: ReactElement<ButtonHTMLAttributes<HTMLButtonElement>>;
  title: ReactNode;
  body: ReactNode;
  onConfirm: () => void;
  confirmLabel?: string;
  cancelLabel?: string;
  destructive?: boolean;
  disabled?: boolean;
}

export function ConfirmPopover({ trigger, title, body, onConfirm, confirmLabel = "Confirm", cancelLabel = "Cancel", destructive, disabled }: ConfirmPopoverProps) {
  const anchor = useRef<HTMLSpanElement>(null);
  const [open, setOpen] = useState(false);
  const id = useId();
  const dismiss = () => {
    setOpen(false);
    anchor.current?.querySelector("button")?.focus({ preventScroll: true });
  };
  return <>
    <span ref={anchor} className="ctl-popover-anchor">{cloneElement(trigger, {
      disabled: disabled || trigger.props.disabled,
      "aria-expanded": open,
      "aria-haspopup": "dialog",
      "aria-controls": open ? id : undefined,
      onClick: (event) => {
        trigger.props.onClick?.(event);
        if (!event.defaultPrevented) setOpen(!open);
      },
    })}</span>
    <Popover anchorRef={anchor} open={open} onClose={() => setOpen(false)} autoFocus id={id} role="dialog" aria-labelledby={`${id}-title`} aria-describedby={`${id}-body`} className="ctl-confirm">
      <div id={`${id}-title`} className="ctl-overlay-title">{title}</div>
      <div id={`${id}-body`} className="ctl-overlay-body">{body}</div>
      <div className="ctl-confirm-actions">
        <Button onClick={dismiss}>{cancelLabel}</Button>
        <Button variant={destructive ? "destructive" : "primary"} onClick={() => { dismiss(); onConfirm(); }}>{confirmLabel}</Button>
      </div>
    </Popover>
  </>;
}
