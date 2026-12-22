import { cn } from "@/lib/utils";
import type { ButtonHTMLAttributes, Ref } from "react";
import { GlassSurface } from "./glass/GlassSurface";

export type IconButtonProps = Omit<
  ButtonHTMLAttributes<HTMLButtonElement>,
  "aria-label" | "aria-pressed"
> & {
  label: string;
  pressed?: boolean;
  glass?: boolean;
  glassClassName?: string;
  contentClassName?: string;
  ref?: Ref<HTMLButtonElement>;
};

export function IconButton({
  children,
  className,
  contentClassName,
  glass = false,
  glassClassName,
  label,
  pressed,
  ref,
  type = "button",
  ...props
}: IconButtonProps) {
  return (
    <button
      {...props}
      ref={ref}
      type={type}
      aria-label={label}
      aria-pressed={pressed}
      className={cn(
        "inline-flex items-center justify-center select-none transition",
        "text-[#737373] dark:text-[#8a8a8a]",
        "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-neutral-900 dark:focus-visible:outline-neutral-100",
        glass && "relative isolate",
        className,
      )}
    >
      {glass ? <GlassSurface variant="button" className={glassClassName ?? "inset-0 z-0"} /> : null}
      {glass ? (
        <span
          className={cn("relative z-10 inline-flex items-center justify-center", contentClassName)}
        >
          {children}
        </span>
      ) : (
        children
      )}
    </button>
  );
}
