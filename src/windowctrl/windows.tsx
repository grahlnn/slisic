import { cn } from "@/lib/utils";
import { icons } from "@/src/assets/icons";
import { IconButton } from "@/src/components/IconButton";
import { Window } from "@tauri-apps/api/window";
import type React from "react";
import { type PropsWithChildren, memo, useMemo } from "react";
import ReactDOM from "react-dom";
import { useIsWindowFocus } from "../flow/windowFocus";
import { useIsWindowMaximized } from "../flow/windowMaximized";
import { getWindowControlsPortal } from "./portal";

const windowsControlsPortal = getWindowControlsPortal();

interface WindowsButtonProps extends PropsWithChildren {
  label: string;
  onClick?: () => void;
  className?: string;
  title?: string;
  color?: string;
  emphasizeColor?: string;
  isWindowFocused?: boolean;
}

const WindowsButton = memo(function WindowsButton({
  children,
  label,
  onClick,
  title,
  color,
  className,
  emphasizeColor,
  isWindowFocused,
}: WindowsButtonProps) {
  return (
    <div
      className={cn([
        !isWindowFocused && "opacity-30 hover:opacity-100 focus-within:opacity-100",
        "transition-all duration-300",
      ])}
    >
      <IconButton
        label={label}
        onClick={onClick}
        className={cn(
          "h-8 w-11.5",
          "opacity-60 hover:opacity-100 focus-visible:opacity-100",
          "text-[#090909] dark:text-[#f6f6f6]",
          "focus-visible:-outline-offset-2",
          "transition-all",
          "pointer-events-auto",
          color
            ? "hover:bg-(--hover-bg-color) hover:text-(--hover-text-color)"
            : "hover:bg-black/5 dark:hover:bg-white/5",
          className,
        )}
        style={{
          ...(color ? ({ "--hover-bg-color": color } as React.CSSProperties) : {}),
          ...(emphasizeColor
            ? ({ "--hover-text-color": emphasizeColor } as React.CSSProperties)
            : {}),
        }}
        title={title ?? label}
      >
        {children}
      </IconButton>
    </div>
  );
});

const WindowsControlsCore = memo(function WindowsControlsCore() {
  const appWindow = useMemo(() => Window.getCurrent(), []);
  const maximized = useIsWindowMaximized();
  const windowFocused = useIsWindowFocus();

  return (
    <div className={cn(["flex items-center z-9999 relative transition duration-300"])}>
      <WindowsButton
        label="Minimize"
        onClick={() => appWindow.minimize()}
        isWindowFocused={windowFocused}
      >
        <icons.minus size={14} />
      </WindowsButton>
      <WindowsButton
        label={maximized ? "Restore" : "Maximize"}
        onClick={() => appWindow.toggleMaximize()}
        isWindowFocused={windowFocused}
      >
        {maximized ? <icons.stacksquare size={14} /> : <icons.square size={14} />}
      </WindowsButton>
      <WindowsButton
        label="Close"
        onClick={() => appWindow.close()}
        color="#e81123"
        emphasizeColor="#f0f0f0"
        isWindowFocused={windowFocused}
      >
        <icons.xmark />
      </WindowsButton>
    </div>
  );
});

function WindowsControlsPortal() {
  return ReactDOM.createPortal(
    <div
      style={{
        position: "fixed",
        top: 0,
        right: 0,
        zIndex: 99999,
      }}
    >
      <WindowsControlsCore />
    </div>,
    windowsControlsPortal,
  );
}

export default WindowsControlsPortal;
