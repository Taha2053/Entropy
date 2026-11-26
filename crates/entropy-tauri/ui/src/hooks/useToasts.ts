import { useCallback, useRef, useState } from "react";

export type Toast = { id: number; message: string; tone: "info" | "error" };

const LIFETIME_MS = 3600;

export function useToasts() {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const next = useRef(0);

  const push = useCallback((message: string, tone: Toast["tone"] = "info") => {
    const id = (next.current += 1);
    setToasts((list) => [...list, { id, message, tone }]);
    window.setTimeout(() => setToasts((list) => list.filter((t) => t.id !== id)), LIFETIME_MS);
  }, []);

  return { toasts, push };
}
