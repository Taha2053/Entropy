import * as React from "react";
import { cn } from "@/lib/utils";

function Input({ className, type, ...props }: React.ComponentProps<"input">) {
  return (
    <input
      type={type}
      data-slot="input"
      className={cn(
        "h-11 w-full min-w-0 rounded-full border border-[var(--line-strong)] bg-[var(--surface)] px-4 text-[16px] text-[var(--ink)] placeholder:text-[var(--muted)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--blue)] aria-invalid:border-[var(--error)] disabled:opacity-60",
        className,
      )}
      {...props}
    />
  );
}

export { Input };
