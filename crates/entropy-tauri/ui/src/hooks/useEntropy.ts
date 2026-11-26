import { useCallback, useEffect, useRef, useState } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { api, errorMessage } from "@/lib/api";
import type { AppInfo, JobProgress, JobResult, JobStatus, ProcessingEvent, Settings } from "@/lib/types";

export type Job = {
  id: string;
  status: JobStatus;
  progress: JobProgress | null;
  result: JobResult | null;
};

export type Boot =
  | { state: "loading" }
  | { state: "failed"; message: string }
  | { state: "ready"; info: AppInfo; settings: Settings };

type Notify = (message: string, tone: "info" | "error") => void;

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
      offs.push(listen<T>(name, (event) => handler(event.payload)));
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
    on<string>("engine:error", (message) => patchInfo({ engine_ready: false, engine_error: message }));
    on<boolean>("triggers:paused", (paused) => {
      patchInfo({ paused });
      setBoot((b) => (b.state === "ready" ? { ...b, settings: { ...b.settings, triggers_paused: paused } } : b));
    });
    on<Settings>("settings:changed", (settings) => {
      applyHistoryLimit(settings);
      setBoot((b) => (b.state === "ready" ? { ...b, settings } : b));
    });
    on<string>("status:info", (message) => notifyRef.current(message, "info"));
    on<string>("status:error", (message) => notifyRef.current(message, "error"));
    on<ProcessingEvent>("processing:event", (event) => {
      setJobs((prev) => {
        const next = new Map(prev);
        if ("Queued" in event) {
          next.set(event.Queued, { id: event.Queued, status: "Pending", progress: null, result: null });
        } else if ("Progress" in event) {
          const [id, progress] = event.Progress;
          const job = next.get(id);
          next.set(id, { id, status: "Running", progress, result: job?.result ?? null });
        } else if ("Finished" in event) {
          const result = event.Finished;
          next.set(result.id, { id: result.id, status: result.status, progress: null, result });
        } else if ("History" in event) {
          for (const result of event.History) {
            if (!next.has(result.id) || next.get(result.id)?.result) {
              next.set(result.id, { id: result.id, status: result.status, progress: null, result });
            }
          }
        } else if ("Fatal" in event) {
          notifyRef.current(event.Fatal, "error");
        }
        if ("Finished" in event || "History" in event) trimFinished(next, historyLimit.current);
        return next;
      });
    });

    Promise.all([api.appInfo(), api.getSettings()])
      .then(([info, settings]) => {
        if (cancelled) return;
        applyHistoryLimit(settings);
        setBoot({ state: "ready", info, settings });
        // The deferred main WebView missed earlier session events, including
        // when optional history is disabled. The worker snapshot is in-memory.
        if (info.engine_ready) void api.requestHistory().catch(() => undefined);
      })
      .catch((error) => !cancelled && setBoot({ state: "failed", message: errorMessage(error) }));

    return () => {
      cancelled = true;
      for (const off of offs) void off.then((fn) => fn());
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
