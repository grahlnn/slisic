const FOCUSABLE_SELECTOR = [
  'button:not([disabled]):not([tabindex="-1"])',
  'a[href]:not([tabindex="-1"])',
  'input:not([disabled]):not([tabindex="-1"])',
  'select:not([disabled]):not([tabindex="-1"])',
  'textarea:not([disabled]):not([tabindex="-1"])',
  '[tabindex]:not([tabindex="-1"])',
].join(",");

export type FocusContainmentNode = {
  contains: (target: Node | null) => boolean;
};

export type PortalFocusBlurDisposition = "stay" | "defer" | "leave";

export function isTargetWithinElements(
  target: EventTarget | null,
  containers: readonly (FocusContainmentNode | null | undefined)[],
): boolean {
  if (!target || typeof Node === "undefined" || !(target instanceof Node)) {
    return false;
  }

  return containers.some((container) => Boolean(container?.contains(target)));
}

export function resolvePortalFocusBlurDisposition(args: {
  relatedTarget: EventTarget | null;
  containers: readonly (FocusContainmentNode | null | undefined)[];
}): PortalFocusBlurDisposition {
  if (args.relatedTarget === null) {
    return "defer";
  }

  return isTargetWithinElements(args.relatedTarget, args.containers) ? "stay" : "leave";
}

function isElementVisibleForFocus(element: HTMLElement): boolean {
  if (element.hasAttribute("disabled") || element.getAttribute("aria-hidden") === "true") {
    return false;
  }

  if (element.closest('[aria-hidden="true"], [inert]')) {
    return false;
  }

  const ownerWindow = element.ownerDocument.defaultView;
  if (!ownerWindow) {
    return true;
  }

  const style = ownerWindow.getComputedStyle(element);
  return style.visibility !== "hidden" && style.display !== "none";
}

export function getFocusableElements(container: ParentNode | null): HTMLElement[] {
  if (!container) {
    return [];
  }

  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    isElementVisibleForFocus,
  );
}

export function focusFirstInPortalOverlay(overlay: HTMLElement | null): boolean {
  const focusables = getFocusableElements(overlay);
  const first = focusables[0];
  if (!first) {
    return false;
  }

  first.focus();
  return true;
}

export function focusNextElementAfterAnchor(args: {
  anchor: HTMLElement | null;
  overlay: HTMLElement | null;
}): boolean {
  const { anchor, overlay } = args;
  if (!anchor) {
    return false;
  }

  const allFocusables = getFocusableElements(anchor.ownerDocument).filter(
    (element) => !overlay?.contains(element),
  );
  const anchorIndex = allFocusables.indexOf(anchor);
  if (anchorIndex === -1) {
    return false;
  }

  const next = allFocusables[anchorIndex + 1];
  if (!next) {
    return false;
  }

  next.focus();
  return true;
}

export function handlePortalOverlayTabKeyDown(args: {
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "target" | "preventDefault">;
  anchor: HTMLElement | null;
  overlay: HTMLElement | null;
}): boolean {
  if (args.event.key !== "Tab" || !args.overlay) {
    return false;
  }

  const focusables = getFocusableElements(args.overlay);
  if (focusables.length === 0) {
    return false;
  }

  const first = focusables[0];
  const last = focusables[focusables.length - 1];

  if (args.event.shiftKey && args.event.target === first && args.anchor) {
    args.event.preventDefault();
    args.anchor.focus();
    return true;
  }

  if (!args.event.shiftKey && args.event.target === last) {
    if (focusNextElementAfterAnchor({ anchor: args.anchor, overlay: args.overlay })) {
      args.event.preventDefault();
      return true;
    }
  }

  return false;
}
