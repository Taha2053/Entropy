/**
 * Critically damped spring driven by requestAnimationFrame.
 *
 * Uses the closed-form solution of x'' = -w^2 (x - target) - 2w x', so each
 * frame is exact for any frame time: no integration drift, and no oscillation
 * around the target. The loop stops itself once position and velocity are at
 * rest, so an idle page runs no frames at all.
 */
export type Spring = {
  /** Move toward `target`. `instant` jumps there with no animation. */
  set(target: number, instant?: boolean): void;
  value(): number;
  /** Units per second. */
  velocity(): number;
  stop(): void;
};

const REST_DISTANCE = 0.001;
const REST_VELOCITY = 0.005;
const MAX_STEP = 1 / 30;

/** Reads a numeric spring token (e.g. `--spring-glass`) from tokens.css. */
export function tokenNumber(name: string, fallback: number): number {
  const v = parseFloat(getComputedStyle(document.documentElement).getPropertyValue(name));
  return Number.isFinite(v) ? v : fallback;
}

export function createSpring(onFrame: (value: number) => void, initial = 0, omega = 11): Spring {
  let x = initial;
  let v = 0;
  let target = initial;
  let frame = 0;
  let last = 0;

  const tick = (now: number) => {
    const dt = Math.min(Math.max((now - last) / 1000, 0), MAX_STEP);
    last = now;
    const d = x - target;
    const decay = Math.exp(-omega * dt);
    const c = v + omega * d;
    x = target + (d + c * dt) * decay;
    v = (v - omega * c * dt) * decay;

    if (Math.abs(x - target) < REST_DISTANCE && Math.abs(v) < REST_VELOCITY) {
      x = target;
      v = 0;
      frame = 0;
      onFrame(x);
      return;
    }
    onFrame(x);
    frame = requestAnimationFrame(tick);
  };

  const stop = () => {
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
  };

  return {
    set(next, instant = false) {
      target = next;
      if (instant) {
        stop();
        x = next;
        v = 0;
        onFrame(x);
        return;
      }
      if (!frame && Math.abs(x - target) > REST_DISTANCE) {
        last = performance.now();
        frame = requestAnimationFrame(tick);
      }
    },
    value: () => x,
    velocity: () => v,
    stop,
  };
}
