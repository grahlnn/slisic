import { cn } from "@/lib/utils";
import { icons } from "@/src/assets/icons";
import { IconButton } from "@/src/components/IconButton";
import { Window } from "@tauri-apps/api/window";
import type React from "react";
import { type PropsWithChildren, useEffect, useMemo, useState } from "react";
import ReactDOM from "react-dom";
import { useIsWindowFocus } from "../flow/windowFocus";
import { events } from "../cmd/commands";
import { getWindowControlsPortal } from "./portal";

export const MACOS_WINDOW_BUTTON_LABELS = {
  close: "Close window",
  minimize: "Minimize window",
  fullscreen: "Enter fullscreen",
} as const;

interface WindowButtonProps extends PropsWithChildren {
  className?: string;
  label: string;
  onClick?: () => void;
  icon: React.ReactNode;
}

export function WindowButton({ className, label, onClick, icon }: WindowButtonProps) {
  return (
    <IconButton
      label={label}
      className={cn([
        "flex items-center justify-center",
        "h-6 w-6 min-h-6 min-w-6 rounded-full border-0 bg-transparent p-0",
        "focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring",
      ])}
      onClick={onClick}
    >
      <span
        className={cn([
          "flex items-center justify-center",
          "text-center",
          "h-3 w-3 rounded-full bg-[#e5e5e5]/50 dark:bg-[#171717]/50",
          "duration-300 transition",
          className,
        ])}
      >
        {icon}
      </span>
    </IconButton>
  );
}

function Core() {
  const appWindow = useMemo(() => Window.getCurrent(), []);
  const [isFullscreen, setIsFullscreen] = useState<boolean>(false);
  const windowFocused = useIsWindowFocus();

  useEffect(() => {
    const unlisten = events.fullScreenEvent(appWindow).listen((event) => {
      setIsFullscreen(event.payload.is_fullscreen);
    });

    return () => {
      unlisten.then((f) => f());
    };
  }, [appWindow]);

  const iconcn =
    "opacity-0 group-hover:opacity-60 group-focus-within:opacity-60 transition-opacity duration-300 mx-auto my-auto";
  const iconsize = 8;

  return (
    <div
      className={cn([
        "group flex items-center h-8 mx-2.5 gap-0",
        isFullscreen && "opacity-0",
        !windowFocused && "opacity-30 hover:opacity-100 focus-within:opacity-100",
        "transition-all duration-300",
      ])}
    >
      <WindowButton
        label={MACOS_WINDOW_BUTTON_LABELS.close}
        className="group-hover:bg-[#ff5f57] group-focus-within:bg-[#ff5f57]"
        icon={<icons.xmarksm size={iconsize} className={iconcn} />}
        onClick={() => appWindow.close()}
      />
      <WindowButton
        label={MACOS_WINDOW_BUTTON_LABELS.minimize}
        className="group-hover:bg-[#ffbc2e] group-focus-within:bg-[#ffbc2e]"
        icon={<icons.minussm size={iconsize} className={iconcn} />}
        onClick={() => appWindow.minimize()}
      />
      <WindowButton
        label={MACOS_WINDOW_BUTTON_LABELS.fullscreen}
        className="group-hover:bg-[#27c63f] group-focus-within:bg-[#27c63f]"
        icon={<icons.caretMaximizeDiagonal2 size={iconsize} className={iconcn} />}
        onClick={() => {
          appWindow.setFullscreen(true);
          setIsFullscreen(true);
        }}
      />
    </div>
  );
}

function MacOSControlsPortal() {
  const portal = useMemo(
    () => (typeof document === "undefined" ? null : getWindowControlsPortal()),
    [],
  );

  if (!portal) {
    return null;
  }

  return ReactDOM.createPortal(
    <div
      style={{
        position: "fixed",
        top: 0,
        left: 0,
        zIndex: 99999,
      }}
    >
      <Core />
    </div>,
    portal,
  );
}

export default MacOSControlsPortal;
