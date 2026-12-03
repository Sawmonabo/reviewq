import { useId, useRef, useState, useSyncExternalStore } from "react";
import { ApiResponseError } from "../../../api/client";
import type { DeliveryReceipt } from "../../../api/generated/sessions";
import { readReceipt, sendMessage } from "../../../api/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { Icon } from "../../../components/Icon";
import { Notice } from "../../../components/Notice";
import { useResource } from "../../../hooks/useResource";
import { useWorkspaceRecovery } from "../../../hooks/useWorkspaceRecovery";
import { isWorkspaceConnectionFailure } from "../../../hooks/useWorkspaceResource";
import type { DraftStore } from "../../../lib/drafts";
import { describeError } from "../../../lib/presentation";
import { submits } from "../../../lib/submit-key";
import { deliveryLabels } from "../delivery-labels";
import { useDraft } from "../useDraft";
import { submissionAttempts } from "./submission";
import type { SubmissionState } from "./submission";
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
  readonly send?: (text: string, submissionId: string) => Promise<DeliveryReceipt>;
  readonly onAccepted?: () => void;
  readonly disabled?: boolean;
  readonly deliveryPending?: boolean | undefined;
};
type ComposerStatus = { readonly busy: boolean; readonly failure: string | undefined };

const MAX_MESSAGE = 12_000;
const RECEIPT_TIMEOUT_MS = 10_000;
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
  send,
  onAccepted,
  disabled = false,
  deliveryPending = false,
}: Props) {
  const text = useDraft(store, draftKey);
  const input = useId();
  const [managed] = useState(() => submissionAttempts(store));
  const [{ busy, failure }, setStatus] = useState(READY);
  const checking = useRef(false);
  const [rejectedEdit, setRejectedEdit] = useState(false);
  const [composition, setComposition] = useState<string>();
  const current = useSyncExternalStore(managed.subscribe, () => managed.get(draftKey));
  const recoverable =
    (current?.kind === "delivering" && current.receipt.state === "uncertain") ||
    Boolean(current?.failure);
  const observing =
    current && (current.kind === "delivering" || current.failure)
      ? current.submissionId
      : undefined;
  useResource(
    JSON.stringify(["delivery-receipt", target.runId, target.sessionKey, observing]),
    async (signal) => {
      const attempt = managed.get(draftKey);
      if (!observing || attempt?.submissionId !== observing) return { data: null, cursor: "" };
      try {
        const { data, cursor } = await readReceipt(
          target,
          observing,
          AbortSignal.any([signal, AbortSignal.timeout(RECEIPT_TIMEOUT_MS)]),
        );
        signal.throwIfAborted();
        finish(data);
        return { data: null, cursor };
      } catch (error) {
        if (!signal.aborted) rememberError(attempt, error, error);
        throw error;
      }
    },
    observing ? [{ kind: "session", id: target.sessionKey }] : [],
  );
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

  function rememberError(attempt: SubmissionState, error: unknown, lookupError: unknown) {
    if (managed.get(draftKey) !== attempt) return;
    managed.failed(draftKey, attempt, {
      error: describeError(error),
      lookupInterrupted: receiptUnavailable(lookupError),
    });
  }

  async function reconcile(attempt: SubmissionState, retry: boolean) {
    if (busy || checking.current || managed.get(draftKey)?.submissionId !== attempt.submissionId)
      return;
    checking.current = true;
    setStatus(started);
    try {
      const { data } = await readReceipt(
        target,
        attempt.submissionId,
        AbortSignal.timeout(RECEIPT_TIMEOUT_MS),
      );
      finish(data);
    } catch (error) {
      if (
        retry &&
        attempt.kind === "sending" &&
        managed.get(draftKey) === attempt &&
        error instanceof ApiResponseError &&
        error.code === "not_found"
      ) {
        try {
          finish(await attempt.dispatch());
        } catch (retryError) {
          rememberError(attempt, retryError, retryError);
        }
      } else {
        rememberError(attempt, error, error);
      }
    } finally {
      checking.current = false;
      setStatus(settled);
    }
  }

  async function submit() {
    if (!available || managed.get(draftKey)) return;
    const captured = store.freeze(draftKey);
    if (!captured) return;
    const submissionId = crypto.randomUUID();
    const dispatch = () =>
      send?.(captured.text, submissionId) ??
      sendMessage(target, { text: captured.text, submissionId });
    const attempt = {
      kind: "sending",
      submissionId,
      dispatch,
      ...(onAccepted ? { accepted: onAccepted } : {}),
    } as const;
    managed.sent(draftKey, attempt);
    setStatus(started);
    try {
      finish(await dispatch());
    } catch (error) {
      if (error instanceof ApiResponseError && !error.retryable) {
        managed.cleared(draftKey);
        store.finish(draftKey, false);
        setStatus((status) => failed(status, describeError(error)));
      } else {
        try {
          const { data } = await readReceipt(
            target,
            attempt.submissionId,
            AbortSignal.timeout(RECEIPT_TIMEOUT_MS),
          );
          finish(data);
        } catch (lookupError) {
          rememberError(attempt, error, lookupError);
        }
      }
    } finally {
      setStatus(settled);
    }
  }

  useWorkspaceRecovery(
    current?.failure?.lookupInterrupted
      ? { kind: "receipt", label: "Delivery receipt", retry: () => void reconcile(current, false) }
      : undefined,
  );
  const sendLabel = "Send to review agent";
  const pendingLabel =
    current?.kind === "sending" && !recoverable
      ? "Sending…"
      : !recoverable && (current || deliveryPending)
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
          void submit();
        }}
      >
        {current && recoverable && (
          <div className="spread composer-status" role="status">
            <span>
              {current.kind === "delivering" && current.receipt.state === "uncertain"
                ? deliveryLabels.uncertain
                : current.kind === "delivering"
                  ? "Could not check delivery"
                  : "Delivery unconfirmed"}
              {current.failure && ` · ${current.failure.error}`}
            </span>
            <button type="button" disabled={busy} onClick={() => void reconcile(current, false)}>
              Check delivery
            </button>
            {current.kind === "sending" && current.failure && !disabled && (
              <button type="button" disabled={busy} onClick={() => void reconcile(current, true)}>
                Retry same submission
              </button>
            )}
          </div>
        )}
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
              void submit();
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

function receiptUnavailable(error: unknown) {
  return (
    isWorkspaceConnectionFailure(error) ||
    (error instanceof DOMException && error.name === "TimeoutError")
  );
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
