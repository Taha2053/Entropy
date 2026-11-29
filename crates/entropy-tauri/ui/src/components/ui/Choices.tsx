import { Check, ChevronsUpDown } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { clamp, num, reducedMotion, register, kick } from "@/lib/glassLoop";
import { cn } from "@/lib/utils";
import { Popover } from "./Overlays";

type ChoiceValue = string | number;
export interface ChoiceOption<T extends ChoiceValue> {
  value: T;
  label: ReactNode;
  icon?: ReactNode;
  swatch?: string;
  disabled?: boolean;
}

export interface ChoiceProps<T extends ChoiceValue> {
  value: T;
  options: readonly ChoiceOption<T>[];
  onChange: (value: T) => void;
  disabled?: boolean;
  id?: string;
  className?: string;
  "aria-label"?: string;
  "aria-labelledby"?: string;
  "aria-describedby"?: string;
  "aria-invalid"?: boolean;
}

function OptionContent<T extends ChoiceValue>({ option }: { option: ChoiceOption<T> }) {
  return <>
    {option.icon && <span className="ctl-icon" aria-hidden="true">{option.icon}</span>}
    {option.swatch && <span className="ctl-option-swatch" aria-hidden="true" style={{ backgroundColor: option.swatch }} />}
    <span className="ctl-ellipsis">{option.label}</span>
  </>;
}

function nextEnabled<T extends ChoiceValue>(options: readonly ChoiceOption<T>[], from: number, direction: number) {
  for (let offset = 1; offset <= options.length; offset++) {
    const index = ((from + offset * direction) % options.length + options.length) % options.length;
    if (!options[index].disabled) return index;
  }
  return -1;
}

function useThumb(index: number) {
  const thumb = useRef<HTMLSpanElement>(null);
  const spring = useRef({ x: index, v: 0, target: index });
  useLayoutEffect(() => {
    const el = thumb.current;
    if (!el) return;
    const state = spring.current;
    const w = 2 * Math.PI / num(el, "--motion-segmented-response");
    const rest = num(el, "--motion-segmented-rest");
    const paint = () => { el.style.transform = `translateX(${state.x * 100}%)`; };
    paint();
    return register({ step(dt) {
      if (state.x === state.target && state.v === 0) return false;
      // Exact critically damped step, so this never overshoots or depends on frame rate.
      const distance = state.x - state.target;
      const velocity = state.v + w * distance;
      const decay = Math.exp(-w * dt);
      state.x = state.target + (distance + velocity * dt) * decay;
      state.v = (state.v - w * velocity * dt) * decay;
      const done = reducedMotion() || (Math.abs(state.x - state.target) < rest && Math.abs(state.v) < rest);
      if (done) { state.x = state.target; state.v = 0; }
      paint();
      return !done;
    } });
  }, []);
  useLayoutEffect(() => {
    const state = spring.current;
    state.target = index;
    state.v = 0;
    if (reducedMotion()) {
      state.x = index;
      if (thumb.current) thumb.current.style.transform = `translateX(${index * 100}%)`;
    } else if (state.x !== index) kick();
  }, [index]);
  return thumb;
}

export function Segmented<T extends ChoiceValue>({ value, options, onChange, disabled, className, ...props }: ChoiceProps<T>) {
  const index = options.findIndex((option) => option.value === value);
  const focusIndex = index >= 0 && !options[index].disabled ? index : options.findIndex((option) => !option.disabled);
  const thumb = useThumb(Math.max(0, index));
  const group = useRef<HTMLDivElement>(null);
  return <div {...props} ref={group} role="radiogroup" className={cn("ctl-segmented", className)} aria-disabled={disabled}
    style={{ "--segment-count": options.length || 1 } as CSSProperties}>
    <span className="ctl-segmented-thumb" hidden={index < 0} ref={thumb} aria-hidden="true" />
    {options.map((option, i) => <button key={option.value} type="button" role="radio" aria-checked={i === index}
      disabled={disabled || option.disabled} data-divider={i > 0 && i !== index && i - 1 !== index} tabIndex={i === focusIndex ? 0 : -1}
      onClick={() => onChange(option.value)} onKeyDown={(event) => {
        let next: number;
        switch (event.key) {
          case "ArrowDown": case "ArrowRight": next = nextEnabled(options, i, 1); break;
          case "ArrowUp": case "ArrowLeft": next = nextEnabled(options, i, -1); break;
          case "Home": next = nextEnabled(options, -1, 1); break;
          case "End": next = nextEnabled(options, 0, -1); break;
          default: return;
        }
        event.preventDefault();
        if (next >= 0) {
          group.current?.querySelectorAll("button")[next]?.focus();
          onChange(options[next].value);
        }
      }}><OptionContent option={option} /></button>)}
  </div>;
}

export function Select<T extends ChoiceValue>({ value, options, onChange, disabled, className, ...props }: ChoiceProps<T>) {
  const index = options.findIndex((option) => option.value === value);
  const selection = options[index];
  const [expanded, setExpanded] = useState(false);
  const [active, setActive] = useState(-1);
  const open = expanded && !disabled;
  const anchor = useRef<HTMLButtonElement>(null);
  const id = useId();
  const optionId = (i: number) => `${id}-option-${i}`;
  const close = () => setExpanded(false);
  const show = () => {
    setActive(index >= 0 && !selection.disabled ? index : nextEnabled(options, -1, 1));
    setExpanded(true);
  };
  const choose = (i: number) => {
    if (options[i] && !options[i].disabled) { onChange(options[i].value); close(); anchor.current?.focus({ preventScroll: true }); }
  };

  // Reveal the active option inside the list only; `scrollIntoView` would also scroll the page.
  useLayoutEffect(() => {
    if (!open || active < 0) return;
    const option = document.getElementById(`${id}-option-${active}`);
    const list = option?.parentElement;
    if (!option || !list) return;
    const scroller = list.scrollHeight > list.clientHeight ? list : list.parentElement;
    if (!scroller) return;
    const box = option.getBoundingClientRect(), view = scroller.getBoundingClientRect();
    if (box.top < view.top) scroller.scrollTop -= view.top - box.top;
    else if (box.bottom > view.bottom) scroller.scrollTop += box.bottom - view.bottom;
  }, [active, id, open]);

  return <>
    <button {...props} type="button" role="combobox" className={cn("ctl-select", className)} ref={anchor} disabled={disabled}
      aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined} aria-activedescendant={open && active >= 0 ? optionId(active) : undefined}
      onClick={() => open ? close() : show()} onBlur={close}
      onKeyDown={(event) => {
        switch (event.key) {
          case "ArrowDown": case "ArrowUp":
            event.preventDefault();
            if (!open) show(); else setActive(nextEnabled(options, active < 0 && event.key === "ArrowUp" ? 0 : active, event.key === "ArrowDown" ? 1 : -1));
            break;
          case "Home": case "End":
            event.preventDefault(); setExpanded(true); setActive(nextEnabled(options, event.key === "Home" ? -1 : 0, event.key === "Home" ? 1 : -1)); break;
          case "Enter": case " ":
            if (open) { event.preventDefault(); choose(active); }
            break;
          case "Tab": if (open) { choose(active); close(); } break;
          default: break;
        }
      }}>
      {selection && <OptionContent option={selection} />}
      <ChevronsUpDown className="ctl-select-chevron" strokeWidth={1.5} aria-hidden="true" />
    </button>
    <Popover anchorRef={anchor} open={open} onClose={close} matchWidth id={id} role="listbox" aria-label={props["aria-label"]} aria-labelledby={props["aria-labelledby"]}>
      {options.map((option, i) => <div key={option.value} id={optionId(i)} role="option" aria-selected={i === index} aria-disabled={option.disabled}
        className="ctl-option" data-active={i === active} onMouseDown={(event) => event.preventDefault()}
        onPointerMove={() => { if (!option.disabled) setActive(i); }} onClick={() => choose(i)}>
        <span className="ctl-icon ctl-option-check" aria-hidden="true">{i === index && <Check strokeWidth={1.5} />}</span>
        <OptionContent option={option} />
      </div>)}
    </Popover>
  </>;
}

export function boundedStep(value: number, min: number, max: number, step: number) {
  if (value <= min || value >= max) return clamp(value, min, max);
  return clamp(Number((min + Math.round((value - min) / step) * step).toPrecision(12)), min, max);
}
