/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {
  EventCursor,
  GitSha,
  PageCursor,
  ResourceId,
  ReviewId,
  Revision,
  RunId,
  SafeCount,
  SubmissionId,
  UpstreamIdDto
} from "./ids";
import type {FindingConclusion} from "./reports";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NextAction".
 */
export type NextAction = "review" | "waiting_author";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "BatchState".
 */
export type BatchState = "pending" | "reserved" | "executing" | "completed" | "cancelled" | "reconciliation";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResultKind".
 */
export type ResultKind = "final" | "unchanged";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MonitorState".
 */
export type MonitorState = "enabled" | "paused" | "archived";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "EnrollmentState".
 */
export type EnrollmentState = "enabled" | "paused";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "AssessmentPage".
 */
export interface AssessmentPage {
  /**
   * @maxItems 500
   */
  items: FollowupAssessment[];
  nextCursor: PageCursor | null;
  throughBatchId: ResourceId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupAssessment".
 */
export interface FollowupAssessment {
  batchId: ResourceId;
  conclusion: FindingConclusion;
  discussionId: ResourceId;
  findingIds: ResourceId[];
  nextAction: NextAction;
  reason: string;
  receiptId: ResourceId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Batch".
 */
export interface Batch {
  authorityVerified: boolean;
  batchId: ResourceId;
  checkedSha: GitSha | null;
  completedAt: Timestamp | null;
  dueAt: Timestamp | null;
  firstObservedAt: Timestamp;
  generation: Revision;
  holdReason: string | null;
  latestObservedAt: Timestamp;
  memberCount: SafeCount;
  runId: RunId | null;
  state: BatchState;
  submissionId: SubmissionId | null;
  targetSha: GitSha | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Enrollment".
 */
export interface Enrollment {
  batches: Batch[];
  latestCompletedResult: ResultSummary | null;
  monitor: Monitor | null;
  preferences: FollowupPreferences;
  unviewedBatchCount: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResultSummary".
 */
export interface ResultSummary {
  batchId: ResourceId;
  checkedSha: GitSha | null;
  completedAt: Timestamp;
  concernCount: SafeCount;
  /**
   * @maxItems 12
   */
  findingIds:
    | []
    | [ResourceId]
    | [ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId, ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId]
    | [ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId, ResourceId]
    | [
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId
      ]
    | [
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId
      ]
    | [
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId,
        ResourceId
      ];
  kind: ResultKind;
  moreFindingIds: boolean;
  reasonPreview: string | null;
  receiptId: ResourceId | null;
  runId: RunId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Monitor".
 */
export interface Monitor {
  bindingVerified: boolean;
  generation: Revision;
  policyOverride: boolean | null;
  reason: string | null;
  runId: RunId | null;
  selections: SelectedThread[];
  state: MonitorState;
  updatedAt: Timestamp;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SelectedThread".
 */
export interface SelectedThread {
  discussionId: ResourceId | null;
  findingIds: ResourceId[];
  originalNoteId: ResourceId;
  resolved: boolean | null;
  reviewerId: ResourceId | null;
  selected: boolean;
  version: ResourceId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupPreferences".
 */
export interface FollowupPreferences {
  autoReviewConcurrency: number;
  automatic: boolean;
  revision: Revision;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupAssessmentsResponse".
 */
export interface FollowupAssessmentsResponse {
  cursor: EventCursor;
  data: AssessmentPage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupConfigureRequest".
 */
export interface FollowupConfigureRequest {
  expectedGeneration?: Revision | null;
  runId: RunId;
  state: EnrollmentState;
  submissionId: SubmissionId;
  threads: Selection[];
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Selection".
 */
export interface Selection {
  discussionId: ResourceId;
  findingIds?: ResourceId[];
  originalNoteIds: UpstreamIdDto[];
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupEnrollmentResponse".
 */
export interface FollowupEnrollmentResponse {
  cursor: EventCursor;
  data: Enrollment;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupMonitorRequest".
 */
export interface FollowupMonitorRequest {
  expectedGeneration?: Revision | null;
  submissionId: SubmissionId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupMonitorResponse".
 */
export interface FollowupMonitorResponse {
  cursor: EventCursor;
  data: MonitorReceipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MonitorReceipt".
 */
export interface MonitorReceipt {
  batchId: ResourceId | null;
  generation: Revision;
  reviewId: ReviewId;
  state: MonitorState;
  submissionId: SubmissionId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupPreferencesRequest".
 */
export interface FollowupPreferencesRequest {
  autoReviewConcurrency?: number | null;
  automatic?: boolean | null;
  expectedRevision: Revision;
  submissionId: SubmissionId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupPreferencesResponse".
 */
export interface FollowupPreferencesResponse {
  cursor: EventCursor;
  data: FollowupPreferences;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupResultsResponse".
 */
export interface FollowupResultsResponse {
  cursor: EventCursor;
  data: ResultSummaryPage;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResultSummaryPage".
 */
export interface ResultSummaryPage {
  /**
   * @maxItems 100
   */
  items: ResultSummary[];
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
