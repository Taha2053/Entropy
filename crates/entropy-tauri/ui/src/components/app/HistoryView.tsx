import { PlainButton } from "@/components/controls/Controls";
import type { Job } from "@/hooks/useEntropy";
import { api, errorMessage } from "@/lib/api";
import { basename, formatDelta, formatDuration } from "@/lib/format";
import type { AppInfo, JobError, Settings } from "@/lib/types";

type Props = {
  id: string;
  info: AppInfo;
  settings: Settings;
  jobs: Job[];
  onCleared: () => void;
  notify: (message: string, tone: "info" | "error") => void;
};

/** Core `JobError` is an externally tagged enum: `{ Variant: { ... } }`. */
function describeError(error: JobError): string {
  const [variant, body] = Object.entries(error)[0] ?? ["Error", null];
  const fields = (body && typeof body === "object" ? (body as Record<string, unknown>) : {}) as Record<string, unknown>;
  if (typeof fields.message === "string") return fields.message;
  if (typeof fields.path === "string") return `${variant.replace(/([a-z])([A-Z])/g, "$1 $2")}: ${basename(fields.path)}`;
  return variant.replace(/([a-z])([A-Z])/g, "$1 $2");
}

export function HistoryView({ id, info, settings, jobs, onCleared, notify }: Props) {
  const fail = (error: unknown) => notify(errorMessage(error), "error");
  const hasActive = jobs.some((j) => j.status === "Pending" || j.status === "Running");
  const hasFinished = jobs.some((j) => j.result);

  const clear = () =>
    api
      .clearHistory()
      .then(onCleared)
      .catch(fail);

  return (
    <div id={id} role="tabpanel" className="view">
      <section className="card" aria-label="Jobs">
        <div className="card-head">
          <h2>Jobs</h2>
          <span className="spacer" />
          {hasActive && <PlainButton onClick={() => api.cancelAllJobs().catch(fail)}>Cancel all</PlainButton>}
          <PlainButton onClick={() => api.requestHistory().catch(fail)} disabled={!info.engine_ready}>
            Refresh
          </PlainButton>
          <PlainButton onClick={() => void clear()} disabled={!hasFinished}>
            Clear history
          </PlainButton>
        </div>

        {!info.engine_ready && <p className="muted">{info.engine_error ?? "Processing engines are still loading."}</p>}
        {info.engine_ready && !settings.history_enabled && (
          <p className="muted">History is turned off in Settings. Jobs from this session still appear here.</p>
        )}
        {info.engine_ready && jobs.length === 0 && <p className="muted">No jobs yet.</p>}

        <ul className="jobs">
          {jobs.map((job) => {
            const running = job.status === "Pending" || job.status === "Running";
            const outputs = job.result?.outputs ?? [];
            const errors = job.result?.errors ?? [];
            return (
              <li key={job.id} className="job">
                <span className="job-title">
                  {outputs.length > 0 ? basename(outputs[0]) : `Job ${job.id.slice(0, 8)}`}
                  {outputs.length > 1 && <span className="muted"> and {outputs.length - 1} more</span>}
                </span>
                <span className={`job-state${job.status === "Failed" ? " failed" : ""}`}>{job.status.toLowerCase()}</span>
                {running && (
                  <>
                    <span className="job-sub">
                      {job.progress?.current_item ?? (job.status === "Pending" ? "Waiting in queue" : "Starting")}
                    </span>
                    <PlainButton onClick={() => api.cancelJob(job.id).catch(fail)}>Cancel</PlainButton>
                    <span className="progress" aria-hidden="true">
                      <i style={{ transform: `scaleX(${job.progress?.fraction ?? 0})` }} />
                    </span>
                  </>
                )}
                {job.result && (
                  <span className="job-sub mono">
                    {formatDuration(job.result.duration_ms)}
                    {job.result.size_delta !== null && ` / ${formatDelta(job.result.size_delta)}`}
                  </span>
                )}
                {outputs.length > 0 && (
                  <PlainButton onClick={() => api.openJobOutput(job.id, 0).catch(fail)}>
                    Open output
                  </PlainButton>
                )}
                {errors.length > 0 && (
                  <span className="job-errors">{errors.map(describeError).join("; ")}</span>
                )}
              </li>
            );
          })}
        </ul>
      </section>
    </div>
  );
}
