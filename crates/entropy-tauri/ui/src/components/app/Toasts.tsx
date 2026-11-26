import type { Toast } from "@/hooks/useToasts";

export function Toasts({ toasts }: { toasts: Toast[] }) {
  return (
    <div className="toasts" role="status" aria-live="polite">
      {toasts.map((toast) => (
        <div key={toast.id} className={`toast${toast.tone === "error" ? " error" : ""}`}>
          {toast.message}
        </div>
      ))}
    </div>
  );
}
