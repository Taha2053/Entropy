"use client";

import { useState, type FormEvent } from "react";
import { SITE } from "@/config";

type Status = "idle" | "sending" | "done" | "error" | "unavailable";

export function WaitlistForm({ enabled }: { enabled: boolean }) {
  const [status, setStatus] = useState<Status>(enabled ? "idle" : "unavailable");
  const [message, setMessage] = useState("");

  async function submit(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const form = e.currentTarget;
    const data = new FormData(form);
    setStatus("sending");
    setMessage("");
    try {
      const res = await fetch("/api/waitlist", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ email: data.get("email"), website: data.get("website") }),
      });
      const body = (await res.json().catch(() => ({}))) as { error?: string };
      if (res.status === 503) {
        setStatus("unavailable");
        setMessage(body.error ?? "The waitlist is not connected yet.");
        return;
      }
      if (!res.ok) {
        setStatus("error");
        setMessage(body.error ?? "Something went wrong. Try again.");
        return;
      }
      setStatus("done");
      form.reset();
    } catch {
      setStatus("error");
      setMessage("Network error. Try again.");
    }
  }

  if (status === "unavailable" && !message) {
    return (
      <p className="text-sm text-[var(--muted)]" role="status">
        Release notes are not connected yet. Watch the <a className="underline underline-offset-4" href={SITE.repoUrl}>repository</a> for updates.
      </p>
    );
  }

  if (status === "done") {
    return (
      <p role="status" className="text-sm text-[var(--done)]">
        Thanks. You are on the list.
      </p>
    );
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-3" aria-describedby="waitlist-status">
      <label className="block text-sm" htmlFor="email">Email address</label>
      <div className="flex gap-2">
        <input
          id="email"
          name="email"
          type="email"
          autoComplete="email"
          required
          disabled={status === "sending"}
          className="min-w-0 flex-1 rounded-md border border-[var(--line)] bg-[var(--surface)] px-3 py-2 text-sm"
        />
        {/* Honeypot: hidden from people and assistive tech; bots tend to fill it. */}
        <input name="website" tabIndex={-1} autoComplete="off" aria-hidden="true" className="absolute -left-[9999px] h-0 w-0 opacity-0" />
        <button
          type="submit"
          disabled={status === "sending"}
          className="rounded-md bg-[var(--accent)] px-4 py-2 text-sm font-medium text-white disabled:opacity-60"
        >
          {status === "sending" ? "Sending…" : "Notify me"}
        </button>
      </div>
      <p id="waitlist-status" role="status" aria-live="polite" className="min-h-[1.25rem] text-sm text-[var(--muted)]">
        {message}
      </p>
    </form>
  );
}
