import type { DeliveryReceipt } from "../../../api/generated/sessions";
import type { DraftStore } from "../../../lib/drafts";
import { AttemptStore } from "../attempt-store";

/**
 * Where one message is on its way to the agent: sent and waiting for the service's answer, or
 * accepted and followed by its delivery receipt. Either can carry the last failure to read it.
 * A draft with no state is being edited.
 */
export type SubmissionState = (
  | {
      readonly kind: "sending";
      readonly submissionId: string;
      readonly dispatch: () => Promise<DeliveryReceipt>;
      readonly accepted?: () => void;
    }
  | {
      readonly kind: "delivering";
      readonly submissionId: string;
      readonly receipt: DeliveryReceipt;
    }
) & { readonly failure?: SubmissionFailure };

type SubmissionFailure = { readonly error: string; readonly lookupInterrupted: boolean };

const registries = new WeakMap<DraftStore, SubmissionAttempts>();

/** The submissions of one draft store, by draft key, changed only through the moves below. */
class SubmissionAttempts extends AttemptStore<SubmissionState> {
  sent(key: string, state: Extract<SubmissionState, { kind: "sending" }>) {
    this.set(key, state);
  }

  /** Follows `receipt`, keeping the stored state when it already shows that receipt state. */
  receiptRead(key: string, state: SubmissionState, receipt: DeliveryReceipt) {
    if (state.kind === "delivering" && state.receipt.state === receipt.state && !state.failure)
      return;
    this.set(key, { kind: "delivering", submissionId: state.submissionId, receipt });
  }

  failed(key: string, state: SubmissionState, failure: SubmissionFailure) {
    this.set(key, { ...state, failure });
  }

  cleared(key: string) {
    this.set(key, undefined);
  }
}

/** The one submission registry every composer of `store` shares. */
export function submissionAttempts(store: DraftStore) {
  const existing = registries.get(store);
  if (existing) return existing;
  const created = new SubmissionAttempts();
  registries.set(store, created);
  return created;
}
