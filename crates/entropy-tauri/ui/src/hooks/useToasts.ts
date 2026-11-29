import { useCallback, useEffect, useRef, useState } from "react";

export type ToastTone = "info" | "success" | "error";
type Toast = { id: number; message: string; tone: ToastTone };
export type Notify = (message: string, tone?: ToastTone) => void;

const LIFETIME_MS = 3600;

export function useToasts() {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const next = useRef(0);

  const timers = useRef(new Map<number, number>());
  const dismiss = useCallback((id: number) => {
    window.clearTimeout(timers.current.get(id));
    timers.current.delete(id);
    setToasts((list) => list.filter((toast) => toast.id !== id));
  }, []);
  const push = useCallback<Notify>((message, tone = "info") => {
    const id = ++next.current;
    setToasts((list) => [...list, { id, message, tone }]);
    timers.current.set(id, window.setTimeout(() => dismiss(id), LIFETIME_MS));
  }, [dismiss]);
  useEffect(() => {
    const active = timers.current;
    return () => {
      for (const timer of active.values()) window.clearTimeout(timer);
      active.clear();
    };
  }, []);
  return { toasts, push, dismiss };
}
