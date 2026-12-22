import type {
  CSSProperties,
  FocusEvent as ReactFocusEvent,
  KeyboardEvent as ReactKeyboardEvent,
  MouseEvent as ReactMouseEvent,
  PointerEvent as ReactPointerEvent,
} from "react";
import { cn } from "@/lib/utils";
import { formatWaveformTimestampAriaText } from "./SpectrumVisualizer.model";

export interface WaveformSliderHandleProps {
  ariaLabel: string;
  armed?: boolean;
  className?: string;
  dataHandle?: "end" | "playhead" | "start";
  disabled?: boolean;
  maxSeconds: number;
  minSeconds: number;
  onBlur?: (event: ReactFocusEvent<HTMLButtonElement>) => void;
  onClick?: (event: ReactMouseEvent<HTMLButtonElement>) => void;
  onFocus?: (event: ReactFocusEvent<HTMLButtonElement>) => void;
  onKeyDown?: (event: ReactKeyboardEvent<HTMLButtonElement>) => void;
  onPointerCancel?: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  onPointerDown?: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  onPointerMove?: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  onPointerUp?: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  style?: CSSProperties;
  tabIndex?: number;
  valueSeconds: number;
}

function normalizeAriaNumber(value: number) {
  if (!Number.isFinite(value) || value <= 0) {
    return 0;
  }

  return Math.round(value * 1_000) / 1_000;
}

export const WAVEFORM_FOCUS_RING_CLASS_NAME =
  "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[#171717] focus-visible:ring-offset-2 focus-visible:ring-offset-[#f5f8fa] dark:focus-visible:ring-[#f5f5f5] dark:focus-visible:ring-offset-[#0a0a0a]";

export function WaveformSliderHandle(props: WaveformSliderHandleProps) {
  const minValue = normalizeAriaNumber(props.minSeconds);
  const maxValue = Math.max(minValue, normalizeAriaNumber(props.maxSeconds));
  const currentValue = Math.min(
    maxValue,
    Math.max(minValue, normalizeAriaNumber(props.valueSeconds)),
  );

  return (
    <button
      type="button"
      role="slider"
      aria-label={props.ariaLabel}
      aria-orientation="horizontal"
      aria-valuemin={minValue}
      aria-valuemax={maxValue}
      aria-valuenow={currentValue}
      aria-valuetext={formatWaveformTimestampAriaText(currentValue)}
      aria-disabled={props.disabled ? true : undefined}
      data-waveform-armed={props.armed ? "true" : undefined}
      data-waveform-handle={props.dataHandle}
      disabled={props.disabled}
      tabIndex={props.tabIndex}
      className={cn(
        "min-h-6 min-w-6 cursor-ew-resize touch-none rounded-sm border-0 bg-transparent p-0",
        WAVEFORM_FOCUS_RING_CLASS_NAME,
        props.armed &&
          "ring-2 ring-[#171717] ring-offset-2 ring-offset-[#f5f8fa] dark:ring-[#f5f5f5] dark:ring-offset-[#0a0a0a]",
        props.className,
      )}
      style={props.style}
      onBlur={props.onBlur}
      onClick={props.onClick}
      onFocus={props.onFocus}
      onKeyDown={props.onKeyDown}
      onPointerCancel={props.onPointerCancel}
      onPointerDown={props.onPointerDown}
      onPointerMove={props.onPointerMove}
      onPointerUp={props.onPointerUp}
    />
  );
}
