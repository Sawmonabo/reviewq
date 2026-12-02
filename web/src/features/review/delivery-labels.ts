import type { DeliveryState } from "../../api/generated";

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
