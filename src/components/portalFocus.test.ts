import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { resolvePortalFocusBlurDisposition } from "./portalFocus";

describe("portalFocus", () => {
  test("defers blur resolution when WebView emits relatedTarget === null", () => {
    assert.equal(
      resolvePortalFocusBlurDisposition({
        relatedTarget: null,
        containers: [],
      }),
      "defer",
    );
  });

  test("stays open when relatedTarget moves into the anchor or portaled overlay", () => {
    const previousNode = globalThis.Node;
    class FakeNode {}
    globalThis.Node = FakeNode as unknown as typeof Node;

    try {
      const overlayButton = new FakeNode();
      const overlay = {
        contains: (target: Node | null) => target === (overlayButton as unknown as Node),
      };
      const anchor = {
        contains: () => false,
      };

      assert.equal(
        resolvePortalFocusBlurDisposition({
          relatedTarget: overlayButton as unknown as EventTarget,
          containers: [anchor, overlay],
        }),
        "stay",
      );
    } finally {
      globalThis.Node = previousNode;
    }
  });

  test("leaves when relatedTarget moves outside both anchor and overlay", () => {
    const previousNode = globalThis.Node;
    class FakeNode {}
    globalThis.Node = FakeNode as unknown as typeof Node;

    try {
      const externalButton = new FakeNode();
      const anchor = {
        contains: () => false,
      };
      const overlay = {
        contains: () => false,
      };

      assert.equal(
        resolvePortalFocusBlurDisposition({
          relatedTarget: externalButton as unknown as EventTarget,
          containers: [anchor, overlay],
        }),
        "leave",
      );
    } finally {
      globalThis.Node = previousNode;
    }
  });
});
