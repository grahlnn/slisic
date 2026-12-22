import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type PropsWithChildren,
} from "react";
import { MotionConfig } from "motion/react";

export type MotionPreferenceMode = "system" | "reduce" | "full";
export type MotionConfigReducedMotion = "always" | "never" | "user";

export const MOTION_PREFERENCE_STORAGE_KEY = "slisic:motion-preference";
const REDUCED_MOTION_MEDIA_QUERY = "(prefers-reduced-motion: reduce)";

export function parseMotionPreferenceMode(value: unknown): MotionPreferenceMode {
  if (value === "reduce" || value === "full" || value === "system") {
    return value;
  }

  return "system";
}

export function readStoredMotionPreference(
  storage?: Pick<Storage, "getItem"> | null,
): MotionPreferenceMode {
  try {
    const targetStorage =
      storage !== undefined ? storage : typeof window !== "undefined" ? window.localStorage : null;
    if (!targetStorage) {
      return "system";
    }

    return parseMotionPreferenceMode(targetStorage.getItem(MOTION_PREFERENCE_STORAGE_KEY));
  } catch {
    return "system";
  }
}

export function writeStoredMotionPreference(
  mode: MotionPreferenceMode,
  storage?: Pick<Storage, "setItem"> | null,
) {
  try {
    const targetStorage =
      storage !== undefined ? storage : typeof window !== "undefined" ? window.localStorage : null;
    if (!targetStorage) {
      return;
    }

    targetStorage.setItem(MOTION_PREFERENCE_STORAGE_KEY, mode);
  } catch {
    // Ignore storage write failures in restricted environments.
  }
}

export function resolveReducedMotion(args: {
  preference: MotionPreferenceMode;
  systemPrefersReducedMotion: boolean;
}) {
  if (args.preference === "reduce") {
    return true;
  }

  if (args.preference === "full") {
    return false;
  }

  return args.systemPrefersReducedMotion;
}

export function resolveMotionConfigReducedMotion(
  preference: MotionPreferenceMode,
): MotionConfigReducedMotion {
  if (preference === "reduce") {
    return "always";
  }

  if (preference === "full") {
    return "never";
  }

  return "user";
}

export function resolveToggledMotionPreference(args: {
  preference: MotionPreferenceMode;
  systemPrefersReducedMotion: boolean;
}): MotionPreferenceMode {
  const currentlyReduced = resolveReducedMotion(args);
  if (!currentlyReduced) {
    return args.systemPrefersReducedMotion ? "system" : "reduce";
  }

  return args.systemPrefersReducedMotion ? "full" : "system";
}

export function resolveDocumentReducedMotionAttribute(args: {
  preference: MotionPreferenceMode;
  systemPrefersReducedMotion: boolean;
}): "true" | "false" | null {
  if (resolveReducedMotion(args)) {
    return "true";
  }

  if (args.preference === "full") {
    return "false";
  }

  return null;
}

function subscribeToSystemReducedMotion(onStoreChange: () => void) {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }

  const mediaQuery = window.matchMedia(REDUCED_MOTION_MEDIA_QUERY);
  const handleChange = () => onStoreChange();
  mediaQuery.addEventListener("change", handleChange);

  return () => {
    mediaQuery.removeEventListener("change", handleChange);
  };
}

function readSystemReducedMotionSnapshot() {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }

  return window.matchMedia(REDUCED_MOTION_MEDIA_QUERY).matches;
}

export function useSystemPrefersReducedMotion() {
  return useSyncExternalStore(
    subscribeToSystemReducedMotion,
    readSystemReducedMotionSnapshot,
    () => false,
  );
}

export type MotionPreferenceContextValue = {
  motionConfigReducedMotion: MotionConfigReducedMotion;
  preference: MotionPreferenceMode;
  reducedMotion: boolean;
  setPreference: (mode: MotionPreferenceMode) => void;
  systemPrefersReducedMotion: boolean;
  toggleReducedMotion: () => void;
};

const MotionPreferenceContext = createContext<MotionPreferenceContextValue | null>(null);

export function MotionPreferenceProvider({
  children,
  initialPreference,
}: PropsWithChildren<{
  initialPreference?: MotionPreferenceMode;
}>) {
  const systemPrefersReducedMotion = useSystemPrefersReducedMotion();
  const [preference, setPreferenceState] = useState<MotionPreferenceMode>(() =>
    initialPreference !== undefined
      ? parseMotionPreferenceMode(initialPreference)
      : readStoredMotionPreference(),
  );

  const setPreference = useCallback((mode: MotionPreferenceMode) => {
    const normalized = parseMotionPreferenceMode(mode);
    setPreferenceState(normalized);
    writeStoredMotionPreference(normalized);
  }, []);

  const toggleReducedMotion = useCallback(() => {
    setPreferenceState((current) => {
      const next = resolveToggledMotionPreference({
        preference: current,
        systemPrefersReducedMotion,
      });
      writeStoredMotionPreference(next);
      return next;
    });
  }, [systemPrefersReducedMotion]);

  useEffect(() => {
    if (typeof window === "undefined") {
      return undefined;
    }

    const handleStorage = (event: StorageEvent) => {
      if (event.key !== MOTION_PREFERENCE_STORAGE_KEY) {
        return;
      }

      setPreferenceState(parseMotionPreferenceMode(event.newValue));
    };

    window.addEventListener("storage", handleStorage);
    return () => {
      window.removeEventListener("storage", handleStorage);
    };
  }, []);

  const reducedMotion = resolveReducedMotion({
    preference,
    systemPrefersReducedMotion,
  });
  const motionConfigReducedMotion = resolveMotionConfigReducedMotion(preference);

  useLayoutEffect(() => {
    if (typeof document === "undefined") {
      return;
    }

    const attributeValue = resolveDocumentReducedMotionAttribute({
      preference,
      systemPrefersReducedMotion,
    });
    if (attributeValue === null) {
      document.documentElement.removeAttribute("data-reduced-motion");
    } else {
      document.documentElement.setAttribute("data-reduced-motion", attributeValue);
    }
  }, [preference, systemPrefersReducedMotion]);

  const value = useMemo<MotionPreferenceContextValue>(
    () => ({
      motionConfigReducedMotion,
      preference,
      reducedMotion,
      setPreference,
      systemPrefersReducedMotion,
      toggleReducedMotion,
    }),
    [
      motionConfigReducedMotion,
      preference,
      reducedMotion,
      setPreference,
      systemPrefersReducedMotion,
      toggleReducedMotion,
    ],
  );

  return (
    <MotionPreferenceContext.Provider value={value}>
      <MotionConfig reducedMotion={motionConfigReducedMotion}>{children}</MotionConfig>
    </MotionPreferenceContext.Provider>
  );
}

const noopSetPreference = () => {};
const noopToggleReducedMotion = () => {};

export function useMotionPreference(): MotionPreferenceContextValue {
  const context = useContext(MotionPreferenceContext);
  const systemPrefersReducedMotion = useSystemPrefersReducedMotion();

  if (context) {
    return context;
  }

  return {
    motionConfigReducedMotion: "user",
    preference: "system",
    reducedMotion: systemPrefersReducedMotion,
    setPreference: noopSetPreference,
    systemPrefersReducedMotion,
    toggleReducedMotion: noopToggleReducedMotion,
  };
}
