import { test } from "node:test";
import assert from "node:assert/strict";
import { checkWaitlistInput } from "./waitlist.ts";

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
