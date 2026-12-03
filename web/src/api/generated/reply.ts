/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor} from "./ids";

/**
 * Stable error codes for the public JSON envelope.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ErrorCode".
 */
export type ErrorCode =
  | "ticket_unverified"
  | "invalid_request"
  | "unauthorized"
  | "forbidden"
  | "not_found"
  | "conflict"
  | "stale_revision"
  | "idempotency_conflict"
  | "cursor_expired"
  | "precondition_failed"
  | "not_connected"
  | "expired"
  | "outdated_tool"
  | "payload_too_large"
  | "range_not_satisfiable"
  | "busy"
  | "unavailable"
  | "internal";
/**
 * A safe error projection suitable for the requesting client.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ErrorBody".
 */
export interface ErrorBody {
  code: ErrorCode;
  message: string;
  retryable: boolean;
  [k: string]: unknown;
}
/**
 * The error envelope for a rejected JSON operation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Failure".
 */
export interface Failure {
  /**
   * The reviews a link target could mean, when it named more than one.
   */
  candidates?: string[] | null;
  cursor: EventCursor | null;
  error: ErrorBody;
  [k: string]: unknown;
}
