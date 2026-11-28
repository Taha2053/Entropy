import { memo, useMemo } from "react";
import { File, ListTodo } from "lucide-react";
import { Button, ConfirmPopover, ProgressBar, SettingsGroup, StatusChip, type ChipStatus } from "@/components/ui";
import type { Job } from "@/hooks/useEntropy";
import type { Notify } from "@/hooks/useToasts";
import { api } from "@/lib/api";
import { friendlyError, jobIssue } from "@/lib/errors";
import { basename, formatDelta, formatDuration } from "@/lib/format";
import type { AppInfo, JobStatus } from "@/lib/types";

const CHIPS: Record<JobStatus, ChipStatus> = {
  Pending: "queued", Running: "running", Completed: "completed", Failed: "failed", Cancelled: "cancelled",
};

export function JobActions({ info, jobs, onCleared, notify }: {
  info: AppInfo; jobs: Job[]; onCleared: () => void; notify: Notify;
}) {
  const hasActive = jobs.some((job) => job.status === "Pending" || job.status === "Running");
  const hasFinished = jobs.some((job) => job.result);
  return <>
    <Button size="sm" disabled={!info.engine_ready} onClick={() => {
      void api.requestHistory().catch((reason) => notify(friendlyError(reason, "Entropy could not refresh job history."), "error"));
    }}>Refresh</Button>
    <ConfirmPopover trigger={<Button size="sm">Cancel all</Button>} title="Cancel all active jobs?"
      body="Jobs still waiting or running will be cancelled." confirmLabel="Cancel all" cancelLabel="Keep jobs"
      destructive disabled={!hasActive} onConfirm={() => {
        void api.cancelAllJobs().catch((reason) => notify(friendlyError(reason, "Entropy could not cancel all jobs."), "error"));
      }} />
    <ConfirmPopover trigger={<Button size="sm">Clear history</Button>} title="Clear job history?"
      body="This removes finished jobs from the list. It does not delete any files." confirmLabel="Clear history"
      destructive disabled={!hasFinished} onConfirm={() => {
        void api.clearHistory().then(onCleared).catch((reason) => {
          notify(friendlyError(reason, "Entropy could not clear job history."), "error");
        });
      }} />
  </>;
}

const JobRow = memo(function JobRow({ job, notify }: { job: Job; notify: Notify }) {
  const active = job.status === "Pending" || job.status === "Running";
  const result = job.result;
  const issues = useMemo(() => result?.errors.map(jobIssue) ?? [], [result]);
  const outputs = result?.outputs ?? [];
  const path = outputs[0] || job.input || issues.find((issue) => issue.path)?.path;
  const title = path ? basename(path) : "Job";
  const progress = job.progress?.fraction ?? 0;
  const current = job.progress?.current_item;
  return <li className="main-job">
    <span className="main-job-file"><File strokeWidth={1.5} aria-hidden="true" /></span>
    <div className="main-job-details">
      <div className="main-job-summary">
        <span className="main-job-name ctl-ellipsis" title={title}>{title}</span>
        {outputs.length > 1 && <span className="main-hint">+{outputs.length - 1} more</span>}
        <StatusChip status={CHIPS[job.status]} />
      </div>
      {active && <>
        <p className="main-hint ctl-ellipsis" title={current ?? undefined}>
          {current ? basename(current) : job.status === "Pending" ? "Waiting in queue" : "Starting…"}
        </p>
        <div className="main-job-progress">
          <ProgressBar value={progress} label={`Progress for ${title}`} />
          <span className="mono">{Math.round(progress * 100)}%</span>
        </div>
      </>}
      {result && <>
        <p className="main-hint mono">
          {result.status === "Completed" && result.size_delta !== null ? `${formatDelta(result.size_delta)} · ` : ""}
          {formatDuration(result.duration_ms)}
        </p>
        {issues.map(({ path, reason }, index) => <p key={index} className="main-job-error selectable">
          {path && basename(path) !== title ? `${basename(path)}: ` : ""}{reason}
        </p>)}
      </>}
    </div>
    {active && <Button size="sm" onClick={() => {
      void api.cancelJob(job.id).catch((reason) => notify(friendlyError(reason, "Entropy could not cancel this job."), "error"));
    }}>Cancel</Button>}
    {!active && outputs.length > 0 && <Button size="sm" onClick={() => {
      void api.openJobOutput(job.id, 0).catch((reason) => notify(friendlyError(reason, "Entropy could not open the output file."), "error"));
    }}>Open</Button>}
  </li>;
});

export function HistoryView({ info, historyEnabled, jobs, notify }: {
  info: AppInfo; historyEnabled: boolean; jobs: Job[]; notify: Notify;
}) {
  return <SettingsGroup title="Job activity">
    {!info.engine_ready && <p className="main-hint main-group-note">{info.engine_error || "Processing engines are still loading."}</p>}
    {!historyEnabled && <p className="main-hint main-group-note">History is turned off. Jobs from this session still appear here.</p>}
    {jobs.length === 0 ? <div className="main-empty">
      <ListTodo strokeWidth={1.5} aria-hidden="true" />
      <h3>No jobs yet</h3>
      <p className="main-hint">Files you convert or edit with the wheel show up here.</p>
    </div> : <ul className="main-jobs">
      {jobs.map((job) => <JobRow key={job.id} job={job} notify={notify} />)}
    </ul>}
  </SettingsGroup>;
}
