import type { DeliveryState, RecordedPurpose } from "../../api/generated/sessions";
import { readable } from "../../lib/presentation";

export const deliveryLabels = {
  queued: "Queued",
  dispatching: "Delivering",
  started: "Delivered",
  uncertain: "Delivery uncertain",
  rejected: "Rejected",
} as const;

export function pendingDelivery(state: DeliveryState) {
  return state === "queued" || state === "dispatching";
}

/** The words for why a message was delivered; a recovery names the agent it recovers. */
export function purposeLabel(purpose: RecordedPurpose, shortName: string) {
  return purpose === "codex_recovery" ? `${shortName} recovery` : readable(purpose);
}
