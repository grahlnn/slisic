import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { resolveToolLabelHostTabIndex, resolveToolLabelPlainTextClassName } from "./toollabel";

describe("ToolLabel text surface", () => {
  test("uses the same canonical line-height wrapper for plain text rendering", () => {
    assert.equal(resolveToolLabelPlainTextClassName(), "inline-block leading-[18px]");
  });

  test("makes ToolLabel keyboard-focusable only when an interactive tool is present", () => {
    assert.equal(
      resolveToolLabelHostTabIndex({
        hasTool: true,
        interactionDisabled: false,
      }),
      0,
    );
    assert.equal(
      resolveToolLabelHostTabIndex({
        hasTool: false,
        interactionDisabled: false,
      }),
      undefined,
    );
    assert.equal(
      resolveToolLabelHostTabIndex({
        hasTool: true,
        interactionDisabled: true,
      }),
      undefined,
    );
    assert.equal(
      resolveToolLabelHostTabIndex({
        explicitTabIndex: -1,
        hasTool: true,
        interactionDisabled: false,
      }),
      -1,
    );
  });
});
