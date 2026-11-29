import type { ComponentPropsWithRef, ButtonHTMLAttributes, ReactNode } from "react";
import { cn } from "@/lib/utils";
import { Tooltip } from "./Tooltip";

export interface ButtonProps extends ComponentPropsWithRef<"button"> {
  variant?: "primary" | "secondary" | "destructive" | "ghost";
  size?: "sm" | "md" | "lg";
  icon?: ReactNode;
}

export function Button({ variant = "secondary", size = "md", icon, className, children, type = "button", ...props }: ButtonProps) {
  return <button type={type} className={cn("ctl-button", className)} data-variant={variant} data-size={size} {...props}>
    {icon && <span className="ctl-icon" aria-hidden="true">{icon}</span>}
    {children != null && <span className="ctl-ellipsis">{children}</span>}
  </button>;
}

export interface IconButtonProps extends Omit<ButtonProps, "children" | "size"> {
  label: string;
  icon: ReactNode;
  tooltip?: boolean;
}

export function IconButton({ label, tooltip = true, variant = "ghost", className, ...props }: IconButtonProps) {
  const button = <Button variant={variant} aria-label={label} className={cn("ctl-icon-button", className)} {...props} />;
  return tooltip ? <Tooltip label={label}>{button}</Tooltip> : button;
}

export interface SwitchProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, "onChange" | "children"> {
  checked: boolean;
  onChange: (checked: boolean) => void;
}

export function Switch({ checked, onChange, onClick, className, ...props }: SwitchProps) {
  return <button {...props} type="button" role="switch" aria-checked={checked} className={cn("ctl-switch", className)}
    onClick={(event) => { onClick?.(event); if (!event.defaultPrevented) onChange(!checked); }}>
    <span aria-hidden="true" />
  </button>;
}
