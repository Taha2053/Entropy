import { cloneElement, isValidElement, useEffect, useId, useLayoutEffect, useRef, useState, type HTMLAttributes, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { clamp, num } from "@/lib/glassLoop";

export function Tooltip({ label, children }: { label: string; children: ReactNode }) {
  const id = useId();
  const anchor = useRef<HTMLSpanElement>(null);
  const layer = useRef<HTMLSpanElement>(null);
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [open, setOpen] = useState(false);
  const wanted = hovered || focused;

  useEffect(() => {
    if (!wanted || !anchor.current) { setOpen(false); return; }
    const timer = window.setTimeout(() => setOpen(true), num(anchor.current, "--motion-tooltip-delay"));
    return () => window.clearTimeout(timer);
  }, [wanted]);

  useLayoutEffect(() => {
    const trigger = anchor.current;
    const tooltip = layer.current;
    if (!open || !trigger || !tooltip) return;
    const gutter = num(tooltip, "--popover-gutter");
    const gap = num(tooltip, "--section-gap");
    const position = () => {
      const bounds = trigger.getBoundingClientRect();
      const left = bounds.left + (bounds.width - tooltip.offsetWidth) / 2;
      const above = bounds.top - tooltip.offsetHeight - gap;
      const below = bounds.bottom + gap;
      tooltip.style.left = `${clamp(left, gutter, document.documentElement.clientWidth - tooltip.offsetWidth - gutter)}px`;
      tooltip.style.top = `${clamp(above >= gutter ? above : below, gutter, document.documentElement.clientHeight - tooltip.offsetHeight - gutter)}px`;
    };
    const dismiss = (event: KeyboardEvent) => { if (event.key === "Escape") setOpen(false); };
    position();
    document.addEventListener("keydown", dismiss);
    document.addEventListener("scroll", position, true);
    window.addEventListener("resize", position);
    return () => {
      document.removeEventListener("keydown", dismiss);
      document.removeEventListener("scroll", position, true);
      window.removeEventListener("resize", position);
    };
  }, [open]);

  const trigger = isValidElement<Pick<HTMLAttributes<HTMLElement>, "aria-describedby">>(children)
    ? cloneElement(children, { "aria-describedby": [children.props["aria-describedby"], open ? id : null].filter(Boolean).join(" ") || undefined })
    : children;
  return <span ref={anchor} className="ctl-tooltip-anchor"
    onPointerEnter={(event) => { if (event.pointerType !== "touch") setHovered(true); }}
    onPointerLeave={() => setHovered(false)}
    onFocus={(event) => { if (event.target.matches(":focus-visible")) setFocused(true); }}
    onBlur={() => setFocused(false)}>
    {trigger}
    {open && createPortal(<span ref={layer} id={id} role="tooltip" className="ctl-tooltip">{label}</span>, document.body)}
  </span>;
}
