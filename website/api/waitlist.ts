// Vercel Edge Function: POST /api/waitlist { email, website } -> 202 | 4xx | 503.
// Holds no state. Forwards the address to WAITLIST_ENDPOINT (set by the
// operator) and never logs the address. `website` is a honeypot field.

export const config = { runtime: "edge" };

const EMAIL = /^[^\s@]{1,64}@[^\s@]{1,253}\.[^\s@]{2,63}$/;
const MAX_BODY_BYTES = 1024;

export type WaitlistInput = { email: unknown; website?: unknown };

export type WaitlistVerdict =
  | { ok: true; email: string }
  | { ok: false; status: 400 | 413 | 415; error: string };

/** Validates a parsed body. Pure, so the rules are testable without a runtime. */
export function checkWaitlistInput(body: WaitlistInput): WaitlistVerdict {
  if (typeof body.website === "string" && body.website.length > 0) {
    // Honeypot filled: pretend success without forwarding.
    return { ok: true, email: "" };
  }
  if (typeof body.email !== "string") {
    return { ok: false, status: 400, error: "Enter an email address." };
  }
  const email = body.email.trim().toLowerCase();
  if (email.length > 254 || !EMAIL.test(email)) {
    return { ok: false, status: 400, error: "Enter a valid email address." };
  }
  return { ok: true, email };
}

export default async function handler(request: Request): Promise<Response> {
  if (request.method !== "POST") {
    return Response.json({ error: "Method not allowed." }, { status: 405, headers: { Allow: "POST" } });
  }
  if (!request.headers.get("content-type")?.includes("application/json")) {
    return Response.json({ error: "Send JSON." }, { status: 415 });
  }
  const raw = await request.text();
  if (raw.length > MAX_BODY_BYTES) {
    return Response.json({ error: "Request too large." }, { status: 413 });
  }
  let body: WaitlistInput;
  try {
    body = JSON.parse(raw) as WaitlistInput;
  } catch {
    return Response.json({ error: "Invalid JSON." }, { status: 400 });
  }
  const verdict = checkWaitlistInput(body);
  if (!verdict.ok) {
    return Response.json({ error: verdict.error }, { status: verdict.status });
  }
  if (verdict.email === "") {
    return Response.json({ ok: true }, { status: 202 });
  }

  const endpoint = process.env.WAITLIST_ENDPOINT;
  if (!endpoint) {
    return Response.json({ error: "The waitlist is not connected yet." }, { status: 503 });
  }
  try {
    const upstream = await fetch(endpoint, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ email: verdict.email, source: "entropy-website" }),
      signal: AbortSignal.timeout(5000),
    });
    if (!upstream.ok) {
      return Response.json({ error: "Could not save your address. Try again later." }, { status: 503 });
    }
  } catch {
    return Response.json({ error: "Could not save your address. Try again later." }, { status: 503 });
  }
  return Response.json({ ok: true }, { status: 202 });
}
