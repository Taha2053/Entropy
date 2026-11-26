/**
 * Shared animation loop for the glass bar and wheel, ported from the Glass
 * Selector Lab (ENTROPY_GLASS_SPEC.md 4.4). Every instance steps in one rAF;
 * the loop stops itself when all of them report rest.
 */
export type Stepper = { step(dt: number, now: number): boolean };

const instances = new Set<Stepper>();
let rafId = 0;
let lastT = 0;

function frame(now: number) {
  const dt = Math.min((now - lastT) / 1000, 1 / 30);
  lastT = now;
  let active = false;
  for (const inst of instances) if (inst.step(dt, now)) active = true;
  rafId = active && instances.size > 0 ? requestAnimationFrame(frame) : 0;
}

export function kick() {
  if (!rafId) {
    lastT = performance.now();
    rafId = requestAnimationFrame(frame);
  }
}

export function register(s: Stepper): () => void {
  instances.add(s);
  return () => {
    instances.delete(s);
    if (instances.size === 0 && rafId) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
  };
}

/** Spring coefficients from response (s) and damping ratio, mass 1. */
export function coeffs(resp: number, zeta: number) {
  const w = (2 * Math.PI) / resp;
  return { w, k: w * w, c: 2 * zeta * w };
}

/** Fixed sub-step of the lab's integrator. */
export const SUBSTEP = 1 / 240;

export const clamp = (v: number, a: number, b: number) => Math.min(b, Math.max(a, v));

export const reducedMotion = () =>
  document.documentElement.dataset.motion === "reduced" ||
  matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Reads a unitless number token from tokens.css. */
export function num(el: Element, name: string): number {
  return parseFloat(getComputedStyle(el).getPropertyValue(name));
}
