import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { MACOS_WINDOW_BUTTON_LABELS } from "./macos";

describe("macos window controls", () => {
  test("defines explicit accessible names for close, minimize, and fullscreen controls", () => {
    assert.deepEqual(MACOS_WINDOW_BUTTON_LABELS, {
      close: "Close window",
      minimize: "Minimize window",
      fullscreen: "Enter fullscreen",
    });
  });
});
