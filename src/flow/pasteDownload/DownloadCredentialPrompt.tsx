import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { sileo } from "sileo";
import { deps, listenDownloadTaskChanged } from "./events";
import {
  applyCredentialTaskChange,
  credentialProviderKey,
  type DownloadCredentialPromptRequest,
} from "./core";

export function dismissCredentialPromptRequest(
  requests: DownloadCredentialPromptRequest[],
  taskId: string,
): DownloadCredentialPromptRequest[] {
  return requests.filter((request) => request.taskId !== taskId);
}

export function canDismissCredentialPrompt(submitting: boolean): boolean {
  return !submitting;
}

export function resolveCredentialPromptError(
  localError: string | null,
  submitError?: string | null,
): string | null {
  return localError ?? submitError ?? null;
}

export function YoutubeCookiePromptContent({
  reason,
  submitError = null,
  onSubmit,
  onDismiss,
}: {
  reason: string;
  submitError?: string | null;
  onSubmit: (value: string) => Promise<void>;
  onDismiss: () => void;
}) {
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const displayedError = resolveCredentialPromptError(error, submitError);

  const submit = async (event?: FormEvent<HTMLFormElement>) => {
    event?.preventDefault();
    if (!value.trim()) {
      setError("Paste YouTube cookies first.");
      textareaRef.current?.focus();
      return;
    }

    setSubmitting(true);
    setError(null);
    try {
      await onSubmit(value);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      setSubmitting(false);
    }
  };

  return (
    <Dialog.Root
      open
      modal
      onOpenChange={(open) => {
        if (!open && canDismissCredentialPrompt(submitting)) {
          onDismiss();
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Content
          aria-modal="true"
          className="fixed right-5 bottom-5 z-[1000] flex w-[min(520px,calc(100vw-40px))] flex-col gap-3 rounded-lg border border-zinc-700 bg-zinc-950 p-4 text-zinc-100 shadow-2xl outline-none"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            if (document.activeElement instanceof HTMLElement) {
              previousFocusRef.current = document.activeElement;
            }
            textareaRef.current?.focus();
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            const previousFocus = previousFocusRef.current;
            if (previousFocus && previousFocus.isConnected) {
              previousFocus.focus();
            }
          }}
          onEscapeKeyDown={(event) => {
            if (!canDismissCredentialPrompt(submitting)) {
              event.preventDefault();
            }
          }}
          onPointerDownOutside={(event) => {
            if (!canDismissCredentialPrompt(submitting)) {
              event.preventDefault();
            }
          }}
          onInteractOutside={(event) => {
            if (!canDismissCredentialPrompt(submitting)) {
              event.preventDefault();
            }
          }}
        >
          <form className="flex flex-col gap-3" onSubmit={submit}>
            <div className="flex flex-col gap-1">
              <Dialog.Title className="text-sm font-semibold text-amber-300">
                YouTube cookies needed
              </Dialog.Title>
              <Dialog.Description className="text-xs leading-4 text-zinc-300">
                Paste exported YouTube cookies in Netscape cookie format. The download will continue
                after the cookie file is saved locally.
              </Dialog.Description>
            </div>
            <p className="text-xs leading-4 text-amber-200/90">{reason}</p>
            <label className="sr-only" htmlFor="youtube-cookies-input">
              Paste exported YouTube cookies in Netscape cookie format. The download will continue
              after the cookie file is saved locally.
            </label>
            <textarea
              ref={textareaRef}
              id="youtube-cookies-input"
              aria-invalid={Boolean(displayedError)}
              aria-describedby="youtube-cookies-error"
              autoComplete="off"
              className="h-28 w-full resize-none rounded-md border border-zinc-600 bg-zinc-950/70 p-2 font-mono text-xs text-zinc-100 outline-none transition placeholder:text-zinc-500 focus:border-amber-400 focus:ring-2 focus:ring-amber-400/25"
              placeholder="Paste cookies.txt content here"
              spellCheck={false}
              value={value}
              onChange={(event) => {
                setValue(event.currentTarget.value);
              }}
            />
            <p
              id="youtube-cookies-error"
              role="alert"
              className={displayedError ? "text-xs leading-4 text-red-300" : "sr-only"}
            >
              {displayedError ?? ""}
            </p>
            <div className="mt-1 flex items-center gap-2">
              <button
                type="submit"
                disabled={submitting}
                className="w-fit rounded-md bg-amber-400 px-3 py-1.5 text-xs font-semibold text-zinc-950 transition hover:bg-amber-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-amber-400/60 disabled:cursor-not-allowed disabled:bg-zinc-700 disabled:text-zinc-400"
              >
                {submitting ? "Saving" : "Continue Download"}
              </button>
              <button
                type="button"
                disabled={submitting}
                onClick={onDismiss}
                className="w-fit rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-zinc-500 hover:bg-zinc-800 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-amber-400/60 disabled:cursor-not-allowed disabled:border-zinc-800 disabled:bg-zinc-900/50 disabled:text-zinc-500"
              >
                Cancel
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export function DownloadCredentialPrompt() {
  const [taskRequests, setTaskRequests] = useState<DownloadCredentialPromptRequest[]>([]);
  const [submittedTaskIds, setSubmittedTaskIds] = useState<Set<string>>(() => new Set());
  const [submitError, setSubmitError] = useState<string | null>(null);
  const activeToastIdRef = useRef<string | null>(null);
  const activeProviderRef = useRef<string | null>(null);
  const lastTaskIdRef = useRef<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;

    void listenDownloadTaskChanged((payload) => {
      setTaskRequests((requests) => applyCredentialTaskChange(requests, payload));
      if (payload.status === "awaiting_credentials") {
        return;
      }
      setSubmittedTaskIds((taskIds) => {
        if (!taskIds.has(payload.task_id)) {
          return taskIds;
        }
        const nextTaskIds = new Set(taskIds);
        nextTaskIds.delete(payload.task_id);
        return nextTaskIds;
      });
    })
      .then((unsubscribe) => {
        if (cancelled) {
          unsubscribe();
          return;
        }
        unlisten = unsubscribe;
      })
      .catch((error) => {
        console.error("Failed to subscribe to download credential requests", error);
      });

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const credentialRequest = useMemo(
    () => taskRequests.find((request) => !submittedTaskIds.has(request.taskId)) ?? null,
    [submittedTaskIds, taskRequests],
  );
  const activeTaskId = credentialRequest?.taskId ?? null;

  useEffect(() => {
    if (!activeTaskId) {
      return;
    }
    if (lastTaskIdRef.current && lastTaskIdRef.current !== activeTaskId) {
      setSubmitError(null);
    }
    lastTaskIdRef.current = activeTaskId;
  }, [activeTaskId]);

  useEffect(() => {
    const provider = credentialRequest ? credentialProviderKey(credentialRequest) : null;
    if (!credentialRequest || !provider || activeProviderRef.current === provider) {
      return;
    }

    if (activeToastIdRef.current) {
      sileo.dismiss(activeToastIdRef.current);
    }

    activeProviderRef.current = provider;
    activeToastIdRef.current = sileo.warning({
      title: "YouTube cookies needed",
      description: "Paste YouTube cookies in the prompt to continue the download.",
      duration: 8000,
    });
  }, [credentialRequest]);

  useEffect(() => {
    if (credentialRequest) {
      return;
    }
    if (activeToastIdRef.current) {
      sileo.dismiss(activeToastIdRef.current);
      activeToastIdRef.current = null;
      activeProviderRef.current = null;
    }
  }, [credentialRequest]);

  if (!credentialRequest) {
    return null;
  }

  return (
    <YoutubeCookiePromptContent
      reason={credentialRequest.request.reason}
      submitError={submitError}
      onDismiss={() => {
        const dismissedTaskId = credentialRequest.taskId;
        setSubmitError(null);
        setTaskRequests((requests) => dismissCredentialPromptRequest(requests, dismissedTaskId));
        if (activeToastIdRef.current) {
          sileo.dismiss(activeToastIdRef.current);
        }
        activeToastIdRef.current = null;
        activeProviderRef.current = null;
      }}
      onSubmit={async (cookies) => {
        const submittedRequest = credentialRequest;
        const submittedTaskId = submittedRequest.taskId;
        const submittedProvider = credentialProviderKey(submittedRequest);
        setSubmitError(null);
        setSubmittedTaskIds((taskIds) => new Set(taskIds).add(submittedTaskId));
        setTaskRequests((requests) =>
          requests.filter((request) => credentialProviderKey(request) !== submittedProvider),
        );
        if (activeToastIdRef.current) {
          sileo.dismiss(activeToastIdRef.current);
        }
        activeToastIdRef.current = null;
        activeProviderRef.current = null;
        try {
          await deps.submitYoutubeCookiesAndResumeDownloadTask(submittedTaskId, cookies);
        } catch (cause) {
          setSubmittedTaskIds((taskIds) => {
            const nextTaskIds = new Set(taskIds);
            nextTaskIds.delete(submittedTaskId);
            return nextTaskIds;
          });
          setTaskRequests((requests) => {
            if (requests.some((request) => request.taskId === submittedTaskId)) {
              return requests;
            }
            return [submittedRequest, ...requests];
          });
          setSubmitError(cause instanceof Error ? cause.message : String(cause));
          throw cause;
        }
      }}
    />
  );
}
