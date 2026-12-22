import { motion, type HTMLMotionProps } from "motion/react";
import { cn } from "@/lib/utils";
import { GlassSurface } from "./glass/GlassSurface";

export function CoverTool({
  text,
  className,
  type = "button",
  onClick,
  ...props
}: Omit<HTMLMotionProps<"button">, "children"> & { text: string }) {
  return (
    <motion.button
      type={type}
      className={cn(
        "relative isolate overflow-visible border-0",
        "text-[12px] trim-cap text-[#404040] dark:text-[#a3a3a3]",
        "bg-[rgb(255_255_255_/_0.34)] backdrop-blur-md backdrop-saturate-150",
        "shadow-[inset_0_0_0_1px_rgb(255_255_255_/_0.48),0_4px_18px_rgb(148_163_184_/_0.08)]",
        "dark:bg-[rgb(82_82_82_/_0.24)]",
        "dark:shadow-[inset_0_0_0_1px_rgb(255_255_255_/_0.08),0_4px_18px_rgb(0_0_0_/_0.22)]",
        "[corner-shape:squircle_squircle_squircle_squircle]",
        "rounded-[25px] px-1 py-1.5",
        "pointer-events-auto cursor-pointer select-none whitespace-nowrap",
        "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring",
        className,
      )}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0 }}
      transition={{ duration: 0.2 }}
      onClick={onClick}
      {...props}
    >
      <GlassSurface variant="button" className="inset-0 z-0" />
      <span className="relative z-10">{text}</span>
    </motion.button>
  );
}
