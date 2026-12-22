import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { applyCredentialTaskChange } from "./core";
import {
  canDismissCredentialPrompt,
  dismissCredentialPromptRequest,
  resolveCredentialPromptError,
} from "./DownloadCredentialPrompt";

describe("DownloadCredentialPrompt helpers", () => {
  test("dismissCredentialPromptRequest removes only the active request and allows a later task to reopen", () => {
    const waiting = applyCredentialTaskChange([], {
      task_id: "task:youtube:1",
      task_url: "https://www.youtube.com/playlist?list=one",
      collection_url: "https://www.youtube.com/playlist?list=one",
      collection_name: "Playlist One",
      status: "awaiting_credentials",
      last_error: "Sign in to confirm you're not a bot.",
      credential_request: {
        provider: "youtube",
        reason: "YouTube wants a bot confirmation before continuing.",
      },
    });

    const dismissed = dismissCredentialPromptRequest(waiting, "task:youtube:1");
    assert.deepEqual(dismissed, []);

    const reopened = applyCredentialTaskChange(dismissed, {
      task_id: "task:youtube:2",
      task_url: "https://www.youtube.com/playlist?list=two",
      collection_url: "https://www.youtube.com/playlist?list=two",
      collection_name: "Playlist Two",
      status: "awaiting_credentials",
      last_error: "Sign in to confirm you're not a bot.",
      credential_request: {
        provider: "youtube",
        reason: "YouTube wants cookies for the next task.",
      },
    });

    assert.equal(reopened.length, 1);
    assert.equal(reopened[0]?.taskId, "task:youtube:2");
    assert.equal(reopened[0]?.request.reason, "YouTube wants cookies for the next task.");
  });

  test("canDismissCredentialPrompt allows dismissal when idle and blocks dismissal while submitting", () => {
    assert.equal(canDismissCredentialPrompt(false), true);
    assert.equal(canDismissCredentialPrompt(true), false);
  });

  test("resolveCredentialPromptError prefers local validation error and falls back to submitError", () => {
    assert.equal(resolveCredentialPromptError(null, null), null);
    assert.equal(resolveCredentialPromptError(null, undefined), null);
    assert.equal(
      resolveCredentialPromptError(null, "Cookie file rejected by backend."),
      "Cookie file rejected by backend.",
    );
    assert.equal(
      resolveCredentialPromptError("Paste YouTube cookies first.", "Cookie file rejected."),
      "Paste YouTube cookies first.",
    );
  });
});
