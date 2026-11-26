import { useLayoutEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";
import "./controls.css";

const num = (el: Element, name: string) => parseFloat(getComputedStyle(el).getPropertyValue(name));

/** Primary button with the drifting colour blob; the label gradient follows the pointer (--tp). */
export function GlowButton({ children, className, ...rest }: ComponentProps<"button"> & { children: ReactNode }) {
  const ref = useRef<HTMLButtonElement>(null);
  return (
    <button
      type="button"
      {...rest}
      ref={ref}
      className={className ? `nbtn ${className}` : "nbtn"}
      onPointerMove={(e) => {
        const b = ref.current!;
        const r = b.getBoundingClientRect();
        const min = num(b, "--btn-tp-min"), span = num(b, "--btn-tp-span");
        b.style.setProperty("--tp", (min + span * Math.min(1, Math.max(0, (e.clientX - r.left) / r.width))).toFixed(3));
        rest.onPointerMove?.(e);
      }}
      onPointerLeave={(e) => {
        ref.current!.style.removeProperty("--tp");
        rest.onPointerLeave?.(e);
      }}
    >
      <span className="blobpos">
        <i className="blob" />
      </span>
      <span className="lbl">{children}</span>
    </button>
  );
}

/** Secondary button: same body, plain label, no blob. `large` gives it the primary button's exact size. */
export function PlainButton({ children, className, large, ...rest }: ComponentProps<"button"> & { children: ReactNode; large?: boolean }) {
  const cls = ["nbtn", "sec", large && "lg", className].filter(Boolean).join(" ");
  return (
    <button type="button" {...rest} className={cls}>
      <span className="lbl">{children}</span>
    </button>
  );
}

/**
 * Spring sampled into WAAPI keyframes, identical to the reference:
 * semi-implicit Euler at 1/480 s, every 8th step kept, stretch from speed.
 */
function sample(x0: number, x1: number, response: number, zeta: number, stretch: number, stretchY: number) {
  const w = (2 * Math.PI) / response, k = w * w, c = 2 * zeta * w;
  let x = x0, v = 0, t = 0, step = 0;
  const dt = 1 / 480, frames: Keyframe[] = [], dist = Math.abs(x1 - x0) || 1;
  while (t < 1.2) {
    const a = -k * (x - x1) - c * v;
    v += a * dt; x += v * dt; t += dt; step++;
    if (step % 8 === 0) {
      const sx = 1 + Math.min(stretch, (Math.abs(v) / (dist * 14)) * stretch), sy = 1 - (sx - 1) * stretchY;
      frames.push({ transform: `translate3d(${x.toFixed(2)}px,0,0) scale(${sx.toFixed(4)},${sy.toFixed(4)})` });
    }
    if (t > 0.1 && Math.abs(x - x1) < 0.05 && Math.abs(v) < 0.5) break;
  }
  frames.push({ transform: `translate3d(${x1}px,0,0)` });
  return { frames, dur: Math.max(120, Math.round(t * 1000)) };
}

/**
 * Light/dark switch. Starts from the system preference, then the user's choice wins.
 * Sets data-theme on <html>.
 */
export function ThemeSwitch() {
  const tgl = useRef<HTMLButtonElement>(null);
  const knob = useRef<HTMLSpanElement>(null);
  const cur = useRef(0);
  const [dark, setDark] = useState(false);

  const go = (isDark: boolean, instant = false) => {
    const t = tgl.current!, kn = knob.current!;
    const travel = t.offsetWidth - num(t, "--tgl-kw") - num(t, "--tgl-knob-inset") * 2;
    const to = isDark ? travel : 0, from = cur.current;
    cur.current = to;
    document.documentElement.setAttribute("data-theme", isDark ? "dark" : "light");
    try { localStorage.setItem("entropy-theme", isDark ? "dark" : "light"); } catch {}
    setDark(isDark);
    if (instant || matchMedia("(prefers-reduced-motion: reduce)").matches) {
      kn.style.transform = `translate3d(${to}px,0,0)`;
      return;
    }
    const sp = sample(from, to, num(t, "--tgl-response"), num(t, "--tgl-zeta"), num(t, "--tgl-stretch"), num(t, "--tgl-stretch-y"));
    kn.style.transform = `translate3d(${to}px,0,0)`;
    kn.animate(sp.frames, { duration: sp.dur, easing: "linear" });
  };

  // Initial theme from stored preference, default to light for first-time visitors.
  useLayoutEffect(() => {
    let pref: string | null = null;
    try { pref = localStorage.getItem("entropy-theme"); } catch {}
    const isDark = pref ? pref === "dark" : false;
    go(isDark, true);
  }, []);

  return (
    <button ref={tgl} type="button" className="tgl" role="switch" aria-checked={dark} aria-label="Dark mode" onClick={() => go(!dark)}>
      <span className="well" />
      <svg className="tgl-ghost tgl-ghost-l ghost l" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" aria-hidden="true">
        <circle cx="12" cy="12" r="4" />
        <path d="M12 2.5v2.2M12 19.3v2.2M2.5 12h2.2M19.3 12h2.2M5.3 5.3l1.6 1.6M17.1 17.1l1.6 1.6M5.3 18.7l1.6-1.6M17.1 6.9l1.6-1.6" />
      </svg>
      <svg className="tgl-ghost tgl-ghost-r ghost r" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
        <path d="M20.5 14.2A8.5 8.5 0 0 1 9.8 3.5a8.5 8.5 0 1 0 10.7 10.7z" />
      </svg>
      <span className="knob" ref={knob}>
        <svg className="sun" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" aria-hidden="true">
          <circle cx="12" cy="12" r="4.6" fill="currentColor" stroke="none" />
          <path d="M12 2v1.4M12 20.6V22M2 12h1.4M20.6 12H22M4.9 4.9l1 1M18.1 18.1l1 1M4.9 19.1l1-1M18.1 5.9l1-1" />
        </svg>
        <svg className="moon" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
          <path d="M20.5 14.2A8.5 8.5 0 0 1 9.8 3.5a8.5 8.5 0 1 0 10.7 10.7z" />
        </svg>
      </span>
    </button>
  );
}
