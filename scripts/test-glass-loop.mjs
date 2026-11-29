import assert from "node:assert/strict";
import { after, afterEach, test } from "node:test";

const originals = {
  request: globalThis.requestAnimationFrame,
  cancel: globalThis.cancelAnimationFrame,
};
const pending = new Map();
let nextId = 0;
let now = performance.now();
const disposers = [];
globalThis.requestAnimationFrame = (callback) => {
  const id = ++nextId;
  pending.set(id, callback);
  return id;
};
globalThis.cancelAnimationFrame = (id) => pending.delete(id);
const { kick, register } = await import("../crates/entropy-tauri/ui/src/lib/glassLoop.ts");

function attach(step) {
  const off = register({ step });
  disposers.push(off);
  return off;
}
function frame(gap = 1000 / 60) {
  now = Math.max(now, performance.now()) + gap;
  const callbacks = [...pending.values()];
  pending.clear();
  for (const callback of callbacks) callback(now);
}
afterEach(() => {
  for (const off of disposers.splice(0)) off();
  assert.equal(pending.size, 0, "disposed controls must leave no scheduled frame");
});
after(() => {
  globalThis.requestAnimationFrame = originals.request;
  globalThis.cancelAnimationFrame = originals.cancel;
});

test("wheel and selector share one frame and stop when both settle", () => {
  let wheel = 0;
  let selector = 0;
  attach(() => ++wheel < 2);
  attach(() => ++selector < 4);
  kick();
  kick();
  assert.equal(pending.size, 1);
  for (let i = 0; i < 4; i++) {
    assert.equal(pending.size, 1);
    frame();
  }
  assert.equal(pending.size, 0);
  const settled = [wheel, selector];
  frame(10000);
  assert.deepEqual([wheel, selector], settled, "idle must execute no animation steps");
});

test("a later selection restarts a settled clock without duplicate scheduling", () => {
  let remaining = 1;
  attach(() => --remaining > 0);
  kick();
  frame();
  assert.equal(pending.size, 0);
  remaining = 2;
  kick();
  kick();
  assert.equal(pending.size, 1);
  frame();
  frame();
  assert.equal(remaining, 0);
  assert.equal(pending.size, 0);
});

test("disposing the last control cancels its pending work", () => {
  let calls = 0;
  const off = attach(() => { calls++; return true; });
  kick();
  off();
  assert.equal(pending.size, 0);
  frame();
  assert.equal(calls, 0);
});

test("disposing one control preserves the other control's animation", () => {
  const off = attach(() => true);
  let remaining = 2;
  attach(() => --remaining > 0);
  kick();
  off();
  assert.equal(pending.size, 1);
  frame();
  frame();
  assert.equal(remaining, 0);
  assert.equal(pending.size, 0);
});

test("self-disposal during a step does not enqueue a ghost frame", () => {
  const off = attach(() => { off(); return true; });
  kick();
  frame();
  assert.equal(pending.size, 0);
});

test("a suspended frame cannot advance springs beyond the shared step cap", () => {
  let received;
  attach((dt) => { received = dt; return false; });
  kick();
  frame(10000);
  assert.equal(received, 1 / 30);
  assert.equal(pending.size, 0);
});
