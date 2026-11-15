import { test } from "node:test";
import assert from "node:assert/strict";
import { checkWaitlistInput, rateLimit, RATE_LIMIT, RATE_WINDOW_MS } from "./waitlist.ts";

test("a valid address is accepted and normalised", () => {
  assert.deepEqual(checkWaitlistInput({ email: "  Ada@Example.org " }), { ok: true, email: "ada@example.org" });
});

test("malformed addresses are rejected with 400", () => {
  for (const email of ["", "no-at-sign", "a@b", "a b@c.de", 42]) {
    const verdict = checkWaitlistInput({ email: email as unknown });
    assert.equal(verdict.ok, false, `expected rejection for ${String(email)}`);
  }
});

test("a filled honeypot reports success without an address to forward", () => {
  assert.deepEqual(checkWaitlistInput({ email: "bot@example.org", website: "http://spam" }), { ok: true, email: "" });
});

test("rate limit allows RATE_LIMIT requests per window per client, then resets", () => {
  const hits = new Map();
  for (let i = 0; i < RATE_LIMIT; i++) assert.equal(rateLimit(hits, "1.2.3.4", 1000), 0);
  assert.ok(rateLimit(hits, "1.2.3.4", 1000) > 0, "request over the limit must wait");
  assert.equal(rateLimit(hits, "5.6.7.8", 1000), 0, "other clients are unaffected");
  assert.equal(rateLimit(hits, "1.2.3.4", 1000 + RATE_WINDOW_MS), 0, "new window resets");
});
