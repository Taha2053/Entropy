import { useCallback, useEffect, useRef, useState } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { Notify } from "@/hooks/useToasts";
import { api } from "@/lib/api";
import { friendlyError } from "@/lib/errors";
import type { AppInfo, JobProgress, JobResult, JobStatus, ProcessingEvent, Settings } from "@/lib/types";

export type Job = {
  id: string;
  status: JobStatus;
  progress: JobProgress | null;
  input: string | null;
  result: JobResult | null;
};

export type Boot =
  | { state: "loading" }
  | { state: "failed"; message: string }
  | { state: "ready"; info: AppInfo; settings: Settings };

/** Active jobs first (queue order), then finished jobs in the order the engine reported them. */
function ordered(jobs: Map<string, Job>): Job[] {
  const all = [...jobs.values()];
  const active = all.filter((j) => j.status === "Pending" || j.status === "Running");
  const done = all.filter((j) => j.status !== "Pending" && j.status !== "Running").reverse();
  return [...active, ...done];
}

/** Drop oldest finished rows only; active jobs must remain cancellable. */
function trimFinished(jobs: Map<string, Job>, limit: number | null) {
  if (limit === null) return;
  let remaining = 0;
  for (const job of jobs.values()) if (job.result) remaining++;
  for (const [id, job] of jobs) {
    if (remaining <= limit) break;
    if (job.result) {
      jobs.delete(id);
      remaining--;
    }
  }
}

/**
 * Loads the startup snapshot and keeps it live from the backend events:
 * engine:ready/error, settings:changed, triggers:paused, processing:event, status:*.
 */
export function useEntropy(notify: Notify) {
  const [boot, setBoot] = useState<Boot>({ state: "loading" });
  const [jobs, setJobs] = useState<Map<string, Job>>(new Map());
  const historyLimit = useRef<number | null>(null);
  const notifyRef = useRef(notify);
  notifyRef.current = notify;

  useEffect(() => {
    let cancelled = false;
    const offs: Promise<UnlistenFn>[] = [];
    const on = <T,>(name: string, handler: (payload: T) => void) => {
      offs.push(listen<T>(name, (event) => { if (!cancelled) handler(event.payload); }));
    };

    const patchInfo = (patch: Partial<AppInfo>) =>
      setBoot((b) => (b.state === "ready" ? { ...b, info: { ...b.info, ...patch } } : b));

    const applyHistoryLimit = (settings: Settings) => {
      if (historyLimit.current === settings.history_limit) return;
      historyLimit.current = settings.history_limit;
      setJobs((previous) => {
        if (previous.size <= settings.history_limit) return previous;
        const next = new Map(previous);
        trimFinished(next, settings.history_limit);
        return next;
      });
    };

    // Listeners first, so no event between the snapshot and subscription is lost.
    on<boolean>("engine:ready", () => {
      patchInfo({ engine_ready: true, engine_error: null });
      void api.requestHistory().catch(() => undefined);
    });
    on<string>("engine:error", (message) => patchInfo({
      engine_ready: false,
      engine_error: friendlyError(message, "Processing engines could not start."),
    }));
    on<boolean>("triggers:paused", (paused) => {
      patchInfo({ paused });
      setBoot((b) => (b.state === "ready" ? { ...b, settings: { ...b.settings, triggers_paused: paused } } : b));
    });
    on<Settings>("settings:changed", (settings) => {
      applyHistoryLimit(settings);
      setBoot((b) => (b.state === "ready" ? { ...b, settings } : b));
    });
    on<string>("status:info", (message) => notifyRef.current(message, "info"));
    on<string>("status:error", (message) => notifyRef.current(friendlyError(message, "Entropy could not complete the action."), "error"));
    on<ProcessingEvent>("processing:event", (event) => {
      if ("Fatal" in event) {
        notifyRef.current(friendlyError(event.Fatal, "Processing stopped unexpectedly."), "error");
        return;
      }
      setJobs((prev) => {
        const next = new Map(prev);
        if ("Queued" in event) {
          next.set(event.Queued, { id: event.Queued, status: "Pending", input: null, progress: null, result: null });
        } else if ("Progress" in event) {
          const [id, progress] = event.Progress;
          const job = next.get(id);
          next.set(id, { id, status: "Running", input: job?.input ?? progress.current_item, progress, result: null });
        } else if ("Finished" in event) {
          const result = event.Finished;
          next.delete(result.id);
          next.set(result.id, { id: result.id, status: result.status, input: prev.get(result.id)?.input ?? null, progress: null, result });
        } else if ("History" in event) {
          for (const result of event.History) {
            if (!next.has(result.id) || next.get(result.id)?.result) {
              next.set(result.id, { id: result.id, status: result.status, input: next.get(result.id)?.input ?? null, progress: null, result });
            }
          }
        }
        if ("Finished" in event || "History" in event) trimFinished(next, historyLimit.current);
        return next;
      });
    });

    Promise.all(offs).then(() => Promise.all([api.appInfo(), api.getSettings()] as const))
      .then(([info, settings]) => {
        if (cancelled) return;
        applyHistoryLimit(settings);
        if (info.engine_error) {
          info.engine_error = friendlyError(info.engine_error, "Processing engines could not start.");
        }
        setBoot({ state: "ready", info, settings });
        // The deferred main WebView missed earlier session events, including
        // when optional history is disabled. The worker snapshot is in-memory.
        if (info.engine_ready) void api.requestHistory().catch(() => undefined);
      })
      .catch((error) => !cancelled && setBoot({
        state: "failed", message: friendlyError(error, "Entropy could not start. Close this window and try again."),
      }));

    return () => {
      cancelled = true;
      for (const off of offs) void off.then((fn) => fn(), () => undefined);
    };
  }, []);

  const clearJobs = useCallback(() => {
    setJobs((prev) => {
      const next = new Map(prev);
      for (const [id, job] of prev) if (job.result) next.delete(id);
      return next;
    });
  }, []);

  return { boot, jobs: ordered(jobs), clearJobs };
}
