import { CircleAlert, CircleCheck, Clock, Info, LoaderCircle, Play, X } from "lucide-react";
import type { HTMLAttributes, ReactNode } from "react";
import { clamp } from "@/lib/glassLoop";
import { cn } from "@/lib/utils";
import { IconButton } from "./Buttons";

export function ProgressBar({ value, label = "Progress", className }: { value?: number; label?: string; className?: string }) {
  const fraction = value === undefined ? undefined : clamp(value, 0, 1);
  return <div className={cn("ctl-progress", className)} role="progressbar" aria-label={label} aria-valuenow={fraction === undefined ? undefined : Math.round(fraction * 100)} data-indeterminate={fraction === undefined}>
    <span style={fraction === undefined ? undefined : { transform: `scaleX(${fraction})` }} />
  </div>;
}

export type ChipStatus = "queued" | "running" | "completed" | "failed" | "cancelled";
const chips = {
  queued: [Clock, "Queued"], running: [Play, "Running"], completed: [CircleCheck, "Completed"],
  failed: [X, "Failed"], cancelled: [X, "Cancelled"],
} as const;
export function StatusChip({ status, children }: { status: ChipStatus; children?: ReactNode }) {
  const [Icon, label] = chips[status];
  return <span className="ctl-status" data-status={status}><Icon strokeWidth={1.5} aria-hidden="true" /><span className="ctl-ellipsis">{children ?? label}</span></span>;
}

const toastIcons = { info: Info, success: CircleCheck, error: CircleAlert, progress: LoaderCircle };
export interface ToastProps {
  variant?: keyof typeof toastIcons;
  title: ReactNode;
  body?: ReactNode;
  progress?: number;
  onClose: () => void;
}

export function Toast({ variant = "info", title, body, progress, onClose }: ToastProps) {
  const Icon = toastIcons[variant];
  return <div className="ctl-toast" data-variant={variant}>
    <Icon strokeWidth={1.5} aria-hidden="true" />
    <div className="ctl-toast-details">
      <div role={variant === "error" ? "alert" : "status"}>
        <div className="ctl-overlay-title">{title}</div>
        {body != null && <div className={cn("ctl-overlay-body", variant === "error" && "selectable")}>{body}</div>}
      </div>
      {variant === "progress" && <div className="ctl-toast-progress"><ProgressBar value={progress} />
        {progress !== undefined && <span>{Math.round(clamp(progress, 0, 1) * 100)}%</span>}
      </div>}
    </div>
    <IconButton label="Dismiss notification" icon={<X strokeWidth={1.5} />} onClick={onClose} />
  </div>;
}

export function ToastStack({ children }: { children: ReactNode }) {
  return <aside className="ctl-toast-stack" aria-label="Notifications">{children}</aside>;
}

export interface SettingsGroupProps extends Omit<HTMLAttributes<HTMLElement>, "title"> { title?: ReactNode }
export function SettingsGroup({ title, children, className, ...props }: SettingsGroupProps) {
  return <section className={cn("ctl-settings-group", className)} {...props}>
    {title != null && <h2 className="ctl-section-title">{title}</h2>}
    <div className="ctl-settings-inset">{children}</div>
  </section>;
}

export interface SettingsRowProps extends Omit<HTMLAttributes<HTMLDivElement>, "children"> {
  label: ReactNode;
  hint?: ReactNode;
  control?: ReactNode;
  children?: ReactNode;
  htmlFor?: string;
  error?: ReactNode;
}
export function SettingsRow({ label, hint, control, children, htmlFor, error, className, ...props }: SettingsRowProps) {
  return <div className={cn("ctl-settings-row", className)} {...props}>
    <div className="ctl-row-description">
      {htmlFor ? <label htmlFor={htmlFor}>{label}</label> : <div>{label}</div>}
      {hint != null && <div className="ctl-row-hint">{hint}</div>}
    </div>
    <div className="ctl-row-control">{control ?? children}{error && <div className="ctl-error" role="alert">{error}</div>}</div>
  </div>;
}

export function PageScroll({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return <div className={cn("ctl-scroll", className)} {...props} />;
}

export function KeyBadge({ children, onAccent, large }: { children: ReactNode; onAccent?: boolean; large?: boolean }) {
  return <kbd className="ctl-key" data-on-accent={onAccent} data-large={large}>{children}</kbd>;
}
