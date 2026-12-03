import { useEffect, useId, useState, useSyncExternalStore } from "react";
import { ApiResponseError } from "../../../api/client";
import type { DeliveryReceipt } from "../../../api/generated/sessions";
import { readReceipt, sendMessage } from "../../../api/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { Icon } from "../../../components/Icon";
import { Notice } from "../../../components/Notice";
import { useResource } from "../../../hooks/useResource";
import type { DraftStore } from "../../../lib/drafts";
import { describeError } from "../../../lib/presentation";
import { submits } from "../../../lib/submit-key";
import { removeValue, savedValue, saveValue } from "../../../lib/view-preferences";
import { useDraft } from "../useDraft";
import { submissionAttempts } from "./submission";
import "./composer.css";

type Props = {
  readonly store: DraftStore;
  readonly target: SessionAddress;
  readonly draftKey: string;
  readonly label: string;
  readonly placeholder?: string;
  readonly targetLabel: string;
  readonly targetTitle?: string;
  readonly draftLabel?: string;
  /** What goes with the text, read when it is sent and kept with it until the service has it. */
  readonly attachment?: string;
  readonly send?: (
    text: string,
    submissionId: string,
    attachment: string,
  ) => Promise<DeliveryReceipt>;
  readonly onAccepted?: (attachment: string) => void;
  readonly disabled?: boolean;
  readonly deliveryPending?: boolean | undefined;
};
type ComposerStatus = { readonly busy: boolean; readonly failure: string | undefined };
/** A submission the service has not admitted yet, kept in the tab's session storage. */
type Unsent = { readonly text: string; readonly submissionId: string; readonly attachment: string };

const MAX_MESSAGE = 12_000;
const RECEIPT_TIMEOUT_MS = 10_000;
/** How long the tab waits before it sends an unanswered submission again, doubling. */
const FIRST_RESEND_MS = 1000;
const LAST_RESEND_MS = 30_000;
const READY: ComposerStatus = { busy: false, failure: undefined };

export function Composer(props: Props) {
  return <MessageComposer key={props.draftKey} {...props} />;
}

function MessageComposer({
  store,
  target,
  draftKey,
  label,
  placeholder = label,
  targetLabel,
  targetTitle,
  draftLabel = label,
  attachment = "",
  send,
  onAccepted,
  disabled = false,
  deliveryPending = false,
}: Props) {
  const text = useDraft(store, draftKey);
  const input = useId();
  const [managed] = useState(() => submissionAttempts(store));
  const [{ busy, failure }, setStatus] = useState(READY);
  const [rejectedEdit, setRejectedEdit] = useState(false);
  const [composition, setComposition] = useState<string>();
  const current = useSyncExternalStore(managed.subscribe, () => managed.get(draftKey));
  const observing = current?.kind === "delivering" ? current.submissionId : undefined;
  useResource(
    JSON.stringify(["delivery-receipt", target.runId, target.sessionKey, observing]),
    async (signal) => {
      const attempt = managed.get(draftKey);
      if (!observing || attempt?.submissionId !== observing) return { data: null, cursor: "" };
      const { data, cursor } = await readReceipt(
        target,
        observing,
        AbortSignal.any([signal, AbortSignal.timeout(RECEIPT_TIMEOUT_MS)]),
      );
      signal.throwIfAborted();
      finish(data);
      return { data: null, cursor };
    },
    observing ? [{ kind: "session", id: target.sessionKey }] : [],
  );
  // A message this tab kept unsent before a reload is sent again under the same ID, with what
  // went with it.
  useEffect(() => {
    const unsent = savedUnsent(draftKey);
    if (unsent && !managed.get(draftKey)) void deliver(unsent);
    // Read once, when the composer of this draft opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const chars = [...text].length;
  const available =
    !disabled && !busy && !current && text.trim().length > 0 && chars <= MAX_MESSAGE;

  function finish(receipt: DeliveryReceipt) {
    const attempt = managed.get(draftKey);
    if (
      attempt?.submissionId !== receipt.submissionId ||
      (attempt.kind === "delivering" && attempt.receipt.updatedAt > receipt.updatedAt)
    )
      return;

    if (receipt.state === "rejected") setStatus((status) => failed(status, "Delivery rejected."));
    if (attempt.kind === "sending") {
      const accepted = receipt.state !== "rejected";
      store.finish(draftKey, accepted);
      if (accepted) attempt.accepted?.();
    }
    if (receipt.state === "rejected" || receipt.state === "started") managed.cleared(draftKey);
    else managed.receiptRead(draftKey, attempt, receipt);
  }

  /**
   * Sends `unsent` until the service answers it, again under the same submission ID after a
   * failure or a reload, which the service admits once however often it comes. A refusal for
   * good ends it with its reason.
   */
  async function deliver(unsent: Unsent) {
    const { text: captured, submissionId, attachment: attached } = unsent;
    saveValue(unsentKey(draftKey), unsent);
    const attempt = {
      kind: "sending",
      submissionId,
      ...(onAccepted ? { accepted: () => onAccepted(attached) } : {}),
    } as const;
    managed.sent(draftKey, attempt);
    setStatus(started);
    try {
      for (let delay = FIRST_RESEND_MS; ; delay = Math.min(delay * 2, LAST_RESEND_MS)) {
        if (managed.get(draftKey) !== attempt) return;
        try {
          const receipt = await (send?.(captured, submissionId, attached) ??
            sendMessage(target, { text: captured, submissionId }));
          removeValue(unsentKey(draftKey));
          finish(receipt);
          return;
        } catch (error) {
          if (error instanceof ApiResponseError && !error.retryable) {
            removeValue(unsentKey(draftKey));
            managed.cleared(draftKey);
            store.finish(draftKey, false);
            setStatus((status) => failed(status, describeError(error)));
            return;
          }
        }
        await new Promise((resolve) => setTimeout(resolve, delay));
      }
    } finally {
      setStatus(settled);
    }
  }

  function submit() {
    if (!available || managed.get(draftKey)) return;
    const captured = store.freeze(draftKey);
    if (!captured) return;
    void deliver({ text: captured.text, submissionId: crypto.randomUUID(), attachment });
  }

  const sendLabel = "Send to review agent";
  const pendingLabel =
    current?.kind === "sending"
      ? "Sending…"
      : current || deliveryPending
        ? "Waiting for agent…"
        : undefined;
  function edit(value: string) {
    setStatus(edited);
    const accepted = store.set(draftKey, draftLabel, value);
    setRejectedEdit(!accepted);
  }

  return (
    <div className={send ? "feedback-composer-shell" : "agent-composer-shell"}>
      <form
        className="composer"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        {failure && <Notice>{failure}</Notice>}
        {rejectedEdit && (
          <Notice>
            Draft storage full. Shorten an existing draft or free space before inserting more text.
          </Notice>
        )}
        <label className={send ? "feedback-label" : "sr-only"} htmlFor={input}>
          {label}
        </label>
        <textarea
          id={input}
          value={composition ?? text}
          rows={send ? 3 : 2}
          placeholder={placeholder}
          onCompositionStart={(event) => setComposition(event.currentTarget.value)}
          onCompositionEnd={(event) => {
            setComposition(undefined);
            edit(event.currentTarget.value);
          }}
          onChange={(event) => {
            if (composition !== undefined) setComposition(event.currentTarget.value);
            else edit(event.currentTarget.value);
          }}
          onKeyDown={(event) => {
            if (submits(event.nativeEvent)) {
              event.preventDefault();
              submit();
            }
          }}
        />
        <div className="composer-bottom">
          <span className="composer-destination" title={targetTitle}>
            {targetLabel}
            {pendingLabel && <span role="status"> · {pendingLabel}</span>}
            <span className="composer-shortcut"> · Enter to send · Shift+Enter for a new line</span>
            {chars > MAX_MESSAGE &&
              ` · ${chars.toLocaleString()} / ${MAX_MESSAGE.toLocaleString()} characters`}
          </span>
          <button
            type="submit"
            className={send ? "primary feedback-send" : "composer-send"}
            aria-label={sendLabel}
            title={busy ? "Submitting…" : sendLabel}
            aria-busy={busy}
            disabled={!available}
          >
            {send ? busy ? "Submitting…" : sendLabel : <Icon name="send" size={16} />}
          </button>
        </div>
      </form>
    </div>
  );
}

/** Where the tab keeps the unsent submission of the draft `draftKey`. */
function unsentKey(draftKey: string) {
  return `unsent-message.${draftKey}`;
}

function savedUnsent(draftKey: string): Unsent | undefined {
  const value = savedValue(unsentKey(draftKey));
  if (typeof value !== "object" || value === null) return undefined;
  const { text, submissionId, attachment } = value as Record<string, unknown>;
  return typeof text === "string" && typeof submissionId === "string"
    ? { text, submissionId, attachment: typeof attachment === "string" ? attachment : "" }
    : undefined;
}

function started(): ComposerStatus {
  return { busy: true, failure: undefined };
}

function failed(status: ComposerStatus, failure: string): ComposerStatus {
  return { ...status, failure };
}

function edited(status: ComposerStatus): ComposerStatus {
  return status.failure === undefined ? status : { ...status, failure: undefined };
}

function settled(status: ComposerStatus): ComposerStatus {
  return status.busy ? { ...status, busy: false } : status;
}
