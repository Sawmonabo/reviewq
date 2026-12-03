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
 * The error envelope for a rejected JSON operation. At most one of `candidates`,
 * `fieldErrors` and `toolText` is set, and each is written only when set.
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
  /**
   * The tool input's refused fields, capped where the reply is written.
   */
  fieldErrors?: FieldError[] | null;
  /**
   * The sentence a model reads alone as the tool's text, for a call that did not run.
   */
  toolText?: string | null;
  [k: string]: unknown;
}
/**
 * One refused field: its JSON Pointer and what to change.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FieldError".
 */
export interface FieldError {
  message: string;
  path: string;
  [k: string]: unknown;
}
