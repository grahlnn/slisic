import assert from "node:assert/strict";
import { describe, test } from "node:test";
import {
  MOTION_PREFERENCE_STORAGE_KEY,
  parseMotionPreferenceMode,
  readStoredMotionPreference,
  resolveDocumentReducedMotionAttribute,
  resolveMotionConfigReducedMotion,
  resolveReducedMotion,
  resolveToggledMotionPreference,
  writeStoredMotionPreference,
} from "./motionPreference";

describe("motionPreference", () => {
  test("parses valid persisted preference modes and defaults invalid values to system", () => {
    assert.equal(parseMotionPreferenceMode("system"), "system");
    assert.equal(parseMotionPreferenceMode("reduce"), "reduce");
    assert.equal(parseMotionPreferenceMode("full"), "full");
    assert.equal(parseMotionPreferenceMode(null), "system");
    assert.equal(parseMotionPreferenceMode("invalid"), "system");
  });

  test("reads and writes persisted motion preference through storage", () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => {
        store.set(key, value);
      },
    };

    assert.equal(readStoredMotionPreference(storage), "system");
    writeStoredMotionPreference("reduce", storage);
    assert.equal(store.get(MOTION_PREFERENCE_STORAGE_KEY), "reduce");
    assert.equal(readStoredMotionPreference(storage), "reduce");

    writeStoredMotionPreference("full", storage);
    assert.equal(readStoredMotionPreference(storage), "full");
  });

  test("resolves reduced motion across system, reduce, and full preferences", () => {
    assert.equal(
      resolveReducedMotion({ preference: "system", systemPrefersReducedMotion: false }),
      false,
    );
    assert.equal(
      resolveReducedMotion({ preference: "system", systemPrefersReducedMotion: true }),
      true,
    );
    assert.equal(
      resolveReducedMotion({ preference: "reduce", systemPrefersReducedMotion: false }),
      true,
    );
    assert.equal(
      resolveReducedMotion({ preference: "reduce", systemPrefersReducedMotion: true }),
      true,
    );
    assert.equal(
      resolveReducedMotion({ preference: "full", systemPrefersReducedMotion: false }),
      false,
    );
    assert.equal(
      resolveReducedMotion({ preference: "full", systemPrefersReducedMotion: true }),
      false,
    );
  });

  test("maps motion preference mode to MotionConfig reducedMotion prop", () => {
    assert.equal(resolveMotionConfigReducedMotion("system"), "user");
    assert.equal(resolveMotionConfigReducedMotion("reduce"), "always");
    assert.equal(resolveMotionConfigReducedMotion("full"), "never");
  });

  test("toggles between paused and resumed motion cleanly with or without OS reduced motion", () => {
    // OS reduced motion OFF: system (motion on) <-> reduce (motion off)
    assert.equal(
      resolveToggledMotionPreference({
        preference: "system",
        systemPrefersReducedMotion: false,
      }),
      "reduce",
    );
    assert.equal(
      resolveToggledMotionPreference({
        preference: "reduce",
        systemPrefersReducedMotion: false,
      }),
      "system",
    );

    // OS reduced motion ON: system (motion off) <-> full (motion on)
    assert.equal(
      resolveToggledMotionPreference({
        preference: "system",
        systemPrefersReducedMotion: true,
      }),
      "full",
    );
    assert.equal(
      resolveToggledMotionPreference({
        preference: "full",
        systemPrefersReducedMotion: true,
      }),
      "system",
    );

    // Cross-state transitions when OS setting changed since last override
    assert.equal(
      resolveToggledMotionPreference({
        preference: "reduce",
        systemPrefersReducedMotion: true,
      }),
      "full",
    );
    assert.equal(
      resolveToggledMotionPreference({
        preference: "full",
        systemPrefersReducedMotion: false,
      }),
      "reduce",
    );
  });

  test("resolves document data-reduced-motion attribute for CSS synchronization", () => {
    assert.equal(
      resolveDocumentReducedMotionAttribute({
        preference: "system",
        systemPrefersReducedMotion: false,
      }),
      null,
    );
    assert.equal(
      resolveDocumentReducedMotionAttribute({
        preference: "system",
        systemPrefersReducedMotion: true,
      }),
      "true",
    );
    assert.equal(
      resolveDocumentReducedMotionAttribute({
        preference: "reduce",
        systemPrefersReducedMotion: false,
      }),
      "true",
    );
    assert.equal(
      resolveDocumentReducedMotionAttribute({
        preference: "full",
        systemPrefersReducedMotion: true,
      }),
      "false",
    );
  });
});
