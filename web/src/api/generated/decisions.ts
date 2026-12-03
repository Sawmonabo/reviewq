/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {CheckpointId, EventCursor, GitSha, ReviewId, Revision, SubmissionId} from "./ids";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Disposition".
 */
export type Disposition = "reviewed" | "waiting_author" | "needs_review";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DecisionResult".
 */
export interface DecisionResult {
  checkpointId: CheckpointId | null;
  decisionRevision: Revision;
  disposition: Disposition | null;
  reviewId: ReviewId;
  reviewedAt: Timestamp | null;
  reviewedSha: GitSha | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewCheckpointRequest".
 */
export interface ReviewCheckpointRequest {
  checkpointId: CheckpointId;
  expectedRevision: Revision;
  expectedSettingsRevision: Revision;
  sourceSha: GitSha;
  submissionId: SubmissionId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewDecisionRequest".
 */
export interface ReviewDecisionRequest {
  checkpointId?: CheckpointId | null;
  disposition: Disposition;
  expectedRevision: Revision;
  expectedSettingsRevision: Revision;
  sourceSha: GitSha;
  submissionId: SubmissionId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewDecisionResponse".
 */
export interface ReviewDecisionResponse {
  cursor: EventCursor;
  data: DecisionResult;
  [k: string]: unknown;
}
