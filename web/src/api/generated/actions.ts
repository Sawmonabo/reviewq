/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {
  EventCursor,
  GitSha,
  ReportHash,
  ResourceId,
  Revision,
  RunId,
  SubmissionId,
  TranscriptItemId,
  TurnId
} from "./ids";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ActionState".
 */
export type ActionState = "working" | "checking" | "completed" | "retry_wait" | "needs_input" | "cancelled";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Approval".
 */
export type Approval = "not_requested" | "unknown" | "absent" | "confirmed";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Intent".
 */
export type Intent = "comments" | "approval" | "both" | "cancel";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Evidence".
 */
export type Evidence = "unknown" | "absent" | "confirmed";
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CurrentActionResponse".
 */
export interface CurrentActionResponse {
  cursor: EventCursor;
  data: PublicationAction | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PublicationAction".
 */
export interface PublicationAction {
  actionId: ResourceId;
  approval: Approval;
  approvalObservedAt: Timestamp | null;
  attempts: number;
  callId: ResourceId | null;
  checkedAt: Timestamp | null;
  intent: Intent;
  lastExecutedSubmissionId: SubmissionId | null;
  lastExecutedTurnId: TurnId | null;
  nextCheckAt: Timestamp | null;
  pendingSubmissionId: SubmissionId | null;
  reason: string | null;
  requestEntryId: TranscriptItemId | null;
  reviewedSha: GitSha | null;
  revision: Revision;
  runId: RunId;
  state: ActionState;
  targets: Target[];
  turnId: TurnId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Target".
 */
export interface Target {
  bodySha256: ReportHash;
  discussionId: ResourceId | null;
  evidence: Evidence;
  noteId: ResourceId | null;
  observedAt: Timestamp | null;
  [k: string]: unknown;
}
