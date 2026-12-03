/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {ResourceId} from "./ids";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResourceKind".
 */
export type ResourceKind =
  | "queue"
  | "queue_sync"
  | "review"
  | "run"
  | "session"
  | "history"
  | "changes"
  | "discussions"
  | "report"
  | "action"
  | "followup"
  | "ticket"
  | "notification"
  | "settings";
/**
 * A terminal replay condition requiring authoritative reads before subscribing again.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResetReason".
 */
export type ResetReason = "cursor_expired" | "cursor_ahead" | "stream_lag";
/**
 * Bounded resource descriptors for an `invalidate` event.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InvalidateEvent".
 */
export interface InvalidateEvent {
  /**
   * @minItems 1
   * @maxItems 32
   */
  resources: [ResourceKey, ...ResourceKey[]];
  [k: string]: unknown;
}
/**
 * Reload one resource or the whole family when its ID is omitted.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResourceKey".
 */
export interface ResourceKey {
  id?: ResourceId;
  kind: ResourceKind;
  [k: string]: unknown;
}
/**
 * The terminal `reset` event body. A reset has no SSE id.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResetEvent".
 */
export interface ResetEvent {
  reason: ResetReason;
  [k: string]: unknown;
}
