/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {Disposition} from "./decisions";
import type {
  BoardId,
  CheckpointId,
  EventCursor,
  GitSha,
  MergeRequestIid,
  PageCursor,
  ProjectId,
  ProviderId,
  ResourceId,
  ReviewId,
  Revision,
  RunId,
  SafeCount,
  SessionKey,
  SprintId,
  TicketKey,
  UserId
} from "./ids";
import type {ErrorBody} from "./reply";
import type {Coverage} from "./reports";
import type {ConnectionsState} from "./settings";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchiveDate".
 */
export type ArchiveDate = "decision" | "report" | "followup";
/**
 * Most recent verified phase on the focused agent session.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FocusedActivity".
 */
export type FocusedActivity = "idle" | "working" | "blocked" | "failed";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchiveMembership".
 */
export type ArchiveMembership = "verified" | "partial" | "unknown";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MergeRequestState".
 */
export type MergeRequestState = "open" | "closed" | "merged";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueueStatus".
 */
export type QueueStatus = "needs_review" | "waiting_author" | "followup" | "reviewed" | "archive";
/**
 * Why a review sits in its stage, from the stage classifier.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "StageReason".
 */
export type StageReason =
  | "closed_mr"
  | "agent_input"
  | "permission_required"
  | "lead_working"
  | "agent_failed"
  | "session_working"
  | "action_verifying"
  | "report_failed"
  | "recovery_pending"
  | "recovery_required"
  | "action_retry"
  | "action_needs_input"
  | "approval_withdrawn"
  | "followup_pending"
  | "followup_working"
  | "followup_ready"
  | "discussion_update"
  | "waiting_author"
  | "awaiting_merge"
  | "report_ready"
  | "decision_required";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunStage".
 */
export type RunStage = "needs_input" | "working" | "waiting" | "archived";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueueRow".
 */
export type QueueRow =
  | (MergeRequestRow & {
      kind: "mr";
      [k: string]: unknown;
    })
  | (UnmatchedTicket & {
      kind: "unmatched_ticket";
      [k: string]: unknown;
    });
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RefreshState".
 */
export type RefreshState = "running" | "succeeded" | "failed" | "superseded";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewSelection".
 */
export type ReviewSelection =
  | {
      leadSessionKey: SessionKey;
      reviewId: ReviewId;
      runId: RunId;
      [k: string]: unknown;
    }
  | {
      leadSessionKey: null;
      reviewId: ReviewId;
      runId: null;
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchiveBoard".
 */
export interface ArchiveBoard {
  available: boolean;
  id: BoardId;
  label: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchiveItem".
 */
export interface ArchiveItem {
  author: NamedUserId | null;
  coverage: Coverage | null;
  currentDisposition: Disposition | null;
  dateSource: ArchiveDate | null;
  draft: boolean;
  focusSessionKey: SessionKey | null;
  focusedActivity: FocusedActivity | null;
  focusedLaunch: FocusedLaunch | null;
  focusedLeadName: string | null;
  focusedProvider: ProviderId | null;
  focusedReportReviewedSha: GitSha | null;
  focusedRunId: RunId | null;
  fullMrReviewedSha: GitSha | null;
  hasAgentQuestions: boolean;
  iid: MergeRequestIid;
  lastActivityAt: Timestamp | null;
  latestMatchingReviewAt: Timestamp | null;
  membership: ArchiveMembership;
  mrState: MergeRequestState;
  ourComments: SafeCount;
  own: boolean;
  personalApproval: boolean | null;
  projectId: ProjectId;
  projectPath: string;
  queueState: QueueStatus;
  reasonKind: StageReason | null;
  registeredLeadCount: SafeCount;
  registeredProviders: ProviderId[];
  reviewId: ReviewId;
  runIds: RunId[];
  runStage: RunStage | null;
  sourceSha: GitSha;
  /**
   * The name the issue tracker gives each of these sprints it named.
   */
  sprintNames: ArchiveSprintName[];
  sprintPairs: SprintPair[];
  tickets: CompactTicket[];
  title: string;
  unreadNonReplyCount: SafeCount;
  unreadReplies: SafeCount;
  updatedAt: Timestamp;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NamedUserId".
 */
export interface NamedUserId {
  id: UserId;
  label: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FocusedLaunch".
 */
export interface FocusedLaunch {
  observedEffort: string | null;
  observedModel: string | null;
  requestedEffort: string | null;
  requestedModel: string | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchiveSprintName".
 */
export interface ArchiveSprintName {
  boardId: BoardId;
  name: string;
  sprintId: SprintId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SprintPair".
 */
export interface SprintPair {
  boardId: BoardId;
  sprintId: SprintId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CompactTicket".
 */
export interface CompactTicket {
  key: TicketKey;
  title: string;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchivePage".
 */
export interface ArchivePage {
  boards: ArchiveBoard[];
  /**
   * @maxItems 100
   */
  items: ArchiveItem[];
  nextCursor: PageCursor | null;
  totalArchived: SafeCount;
  totalMatching: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ArchivePageResponse".
 */
export interface ArchivePageResponse {
  cursor: EventCursor;
  data: ArchivePage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Attention".
 */
export interface Attention {
  followups: FollowupAttention[];
  reports: ReportAttention[];
  sessions: SessionAttention[];
  source: ObservedAttention[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FollowupAttention".
 */
export interface FollowupAttention {
  batchId: ResourceId;
  completedAt: Timestamp;
  receiptId: ResourceId | null;
  runId: RunId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportAttention".
 */
export interface ReportAttention {
  attentionReceiptId: ResourceId;
  receiptId: ResourceId;
  runId: RunId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SessionAttention".
 */
export interface SessionAttention {
  eventId: ResourceId;
  kind: string;
  label: string;
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ObservedAttention".
 */
export interface ObservedAttention {
  eventId: ResourceId;
  kind: string;
  label: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DecisionView".
 */
export interface DecisionView {
  disposition: Disposition | null;
  reviewedAt: Timestamp | null;
  reviewedSha: GitSha | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionCounts".
 */
export interface DiscussionCounts {
  open: SafeCount | null;
  total: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LoadSprintsRequest".
 */
export interface LoadSprintsRequest {
  expectedRevision: Revision;
  /**
   * @minItems 1
   * @maxItems 32
   */
  pairs: [SprintPair, ...SprintPair[]];
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LoadSprintsResponse".
 */
export interface LoadSprintsResponse {
  cursor: EventCursor;
  data: LoadedSprints;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LoadedSprints".
 */
export interface LoadedSprints {
  loadedPairs: SprintPair[];
  settingsRevision: Revision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MergeRequestRow".
 */
export interface MergeRequestRow {
  author: NamedUserId | null;
  coverage: Coverage | null;
  currentDisposition: Disposition | null;
  draft: boolean;
  focusSessionKey: SessionKey | null;
  focusedActivity: FocusedActivity | null;
  focusedLaunch: FocusedLaunch | null;
  focusedLeadName: string | null;
  focusedProvider: ProviderId | null;
  focusedReportReviewedSha: GitSha | null;
  focusedRunId: RunId | null;
  fullMrReviewedSha: GitSha | null;
  hasAgentQuestions: boolean;
  iid: MergeRequestIid;
  lastActivityAt: Timestamp | null;
  mrState: MergeRequestState;
  ourComments: SafeCount;
  own: boolean;
  personalApproval: boolean | null;
  projectId: ProjectId;
  projectPath: string;
  queueState: QueueStatus;
  reasonKind: StageReason | null;
  registeredLeadCount: SafeCount;
  registeredProviders: ProviderId[];
  reviewId: ReviewId;
  runStage: RunStage | null;
  sourceSha: GitSha;
  tickets: CompactTicket[];
  title: string;
  unreadNonReplyCount: SafeCount;
  unreadReplies: SafeCount;
  updatedAt: Timestamp;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NamedBoardId".
 */
export interface NamedBoardId {
  id: BoardId;
  label: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NamedProjectId".
 */
export interface NamedProjectId {
  id: ProjectId;
  label: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueueFacets".
 */
export interface QueueFacets {
  authors: NamedUserId[];
  boards: NamedBoardId[];
  hideInProgress: SafeCount;
  hideReviewed: SafeCount;
  projects: NamedProjectId[];
  sprints: SprintFacet[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SprintFacet".
 */
export interface SprintFacet {
  boardId: BoardId;
  id: SprintId;
  label: string;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueuePage".
 */
export interface QueuePage {
  facets: QueueFacets;
  /**
   * @maxItems 100
   */
  items: QueueRow[];
  nextCursor: PageCursor | null;
  settingsRevision: Revision;
  sync: QueueSync;
  totalMrs: SafeCount;
  totalRows: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "UnmatchedTicket".
 */
export interface UnmatchedTicket {
  assignee: string | null;
  key: TicketKey;
  priority: string | null;
  status: string;
  title: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueueSync".
 */
export interface QueueSync {
  active: boolean;
  error: ErrorBody | null;
  lastAttemptAt: Timestamp | null;
  lastSuccessAt: Timestamp | null;
  mode: ConnectionsState;
  stale: boolean;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueuePageResponse".
 */
export interface QueuePageResponse {
  cursor: EventCursor;
  data: QueuePage;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QueueSyncResponse".
 */
export interface QueueSyncResponse {
  cursor: EventCursor;
  data: QueueSync;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RefreshReceipt".
 */
export interface RefreshReceipt {
  error: ErrorBody | null;
  finishedAt: Timestamp | null;
  refreshId: EventCursor;
  settingsRevision: Revision;
  state: RefreshState;
  totalRows: SafeCount | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RefreshResponse".
 */
export interface RefreshResponse {
  cursor: EventCursor;
  data: RefreshReceipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewOverview".
 */
export interface ReviewOverview {
  attention?: Attention | null;
  checkpointId: CheckpointId | null;
  decision?: DecisionView | null;
  decisionRevision: Revision;
  ourDiscussions?: DiscussionCounts | null;
  review: MergeRequestRow;
  runs: RunSummaryPage;
  settingsRevision: Revision;
  webUrl: string;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunSummaryPage".
 */
export interface RunSummaryPage {
  /**
   * @maxItems 100
   */
  items: RunSummary[];
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunSummary".
 */
export interface RunSummary {
  leadName: string | null;
  leadSessionKey: SessionKey;
  provider: ProviderId;
  runId: RunId;
  startedAt: Timestamp | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewOverviewResponse".
 */
export interface ReviewOverviewResponse {
  cursor: EventCursor;
  data: ReviewOverview;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewSelectionResponse".
 */
export interface ReviewSelectionResponse {
  cursor: EventCursor;
  data: ReviewSelection;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunCard".
 */
export interface RunCard {
  author: NamedUserId | null;
  coverage: Coverage | null;
  currentDisposition: Disposition | null;
  draft: boolean;
  focusSessionKey: SessionKey | null;
  focusedActivity: FocusedActivity | null;
  focusedLaunch: FocusedLaunch | null;
  focusedLeadName: string | null;
  focusedProvider: ProviderId | null;
  focusedReportReviewedSha: GitSha | null;
  focusedRunId: RunId | null;
  fullMrReviewedSha: GitSha | null;
  hasAgentQuestions: boolean;
  iid: MergeRequestIid;
  lastActivityAt: Timestamp | null;
  mrState: MergeRequestState;
  ourComments: SafeCount;
  own: boolean;
  personalApproval: boolean | null;
  projectId: ProjectId;
  projectPath: string;
  queueState: QueueStatus;
  reasonKind: StageReason | null;
  registeredLeadCount: SafeCount;
  registeredProviders: ProviderId[];
  reviewId: ReviewId;
  runIds: RunId[];
  runStage: RunStage | null;
  sourceSha: GitSha;
  tickets: CompactTicket[];
  title: string;
  unreadNonReplyCount: SafeCount;
  unreadReplies: SafeCount;
  updatedAt: Timestamp;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunCards".
 */
export interface RunCards {
  /**
   * @maxItems 100
   */
  items: RunCard[];
  nextCursor: PageCursor | null;
  stageCounts: StageCounts;
  totalMatching: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "StageCounts".
 */
export interface StageCounts {
  archived: SafeCount;
  needsInput: SafeCount;
  waiting: SafeCount;
  working: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunCardsResponse".
 */
export interface RunCardsResponse {
  cursor: EventCursor;
  data: RunCards;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TrackReviewRequest".
 */
export interface TrackReviewRequest {
  expectedRevision: Revision;
  url: string;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TrackReviewResponse".
 */
export interface TrackReviewResponse {
  cursor: EventCursor;
  data: TrackedReview;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TrackedReview".
 */
export interface TrackedReview {
  iid: MergeRequestIid;
  projectId: ProjectId;
  reviewId: ReviewId;
  sourceSha: GitSha;
  [k: string]: unknown;
}
