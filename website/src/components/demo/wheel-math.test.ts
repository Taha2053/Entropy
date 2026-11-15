import { test } from "node:test";
import assert from "node:assert/strict";
import { indexAt, magnetPoint, springSamples, wedgeMid, START_ANGLE } from "./wheel-math.ts";

const HALF = 160;

test("the top wedge is hit at 12 o'clock for a six-wedge wheel", () => {
  assert.equal(indexAt(0, -100, 6, HALF), 0);
});

test("wedges run clockwise from 12 o'clock", () => {
  // Four wedges: centres at 12, 3, 6, 9 o'clock.
  assert.equal(indexAt(100, 0, 4, HALF), 1); // 3 o'clock
  assert.equal(indexAt(0, 100, 4, HALF), 2); // 6 o'clock
  assert.equal(indexAt(-100, 0, 4, HALF), 3); // 9 o'clock
});

test("the hub is the cancel zone and returns no wedge", () => {
  assert.equal(indexAt(0, 0, 6, HALF), -1);
  assert.equal(indexAt(20, -20, 6, HALF), -1);
});

test("points outside the ring return no wedge", () => {
  assert.equal(indexAt(0, -HALF, 6, HALF), -1);
});

test("the boundary between two wedges belongs to the next wedge", () => {
  // Boundary between wedge 0 and wedge 1 for 4 wedges is at -45 degrees.
  const angle = -Math.PI / 4 + 1e-6;
  const r = 100;
  assert.equal(indexAt(Math.cos(angle) * r, Math.sin(angle) * r, 4, HALF), 1);
  assert.equal(indexAt(Math.cos(angle - 2e-6) * r, Math.sin(angle - 2e-6) * r, 4, HALF), 0);
});

test("every wedge's centre maps back to its own index", () => {
  for (const count of [4, 5, 6]) {
    for (let i = 0; i < count; i++) {
      const mid = wedgeMid(i, count);
      assert.equal(indexAt(Math.cos(mid) * 100, Math.sin(mid) * 100, count, HALF), i);
    }
  }
});

test("the magnetic pull moves the pointer onto the wedge centre line", () => {
  const index = 1;
  const count = 6;
  const mid = wedgeMid(index, count);
  const dx = Math.cos(mid) * 100 + 12; // 12px off the centre line
  const dy = Math.sin(mid) * 100;
  const snapped = magnetPoint(dx, dy, index, count, 1);
  const cross = (x: number, y: number) => Math.abs(-Math.sin(mid) * x + Math.cos(mid) * y);
  assert.ok(cross(snapped.x, snapped.y) < 1e-9);
  const half = magnetPoint(dx, dy, index, count, 0.5);
  assert.ok(cross(half.x, half.y) < cross(dx, dy));
  assert.equal(magnetPoint(dx, dy, index, count, 0).x, dx);
});

test("spring samples start at rest, overshoot, and end exactly at the target", () => {
  const samples = springSamples(0.55, 1);
  assert.equal(samples[0], 0.55);
  assert.equal(samples[samples.length - 1], 1);
  assert.ok(Math.max(...samples) > 1, "underdamped spring should overshoot");
});

test("spring rejects critically or over-damped settings", () => {
  assert.throws(() => springSamples(0, 1, { stiffness: 100, damping: 40 }), RangeError);
});

test("the wheel starts at 12 o'clock", () => {
  assert.equal(START_ANGLE, -Math.PI / 2);
});
