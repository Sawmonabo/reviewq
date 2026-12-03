/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {
  EventCursor,
  GitSha,
  PageCursor,
  ProviderId,
  ReportHash,
  ResourceId,
  ReviewId,
  Revision,
  RunId,
  SafeCount,
  SessionKey,
  SubmissionId,
  TranscriptCursor,
  TranscriptGeneration,
  TranscriptItemId,
  TurnId
} from "./ids";
import type {Invocation, LaunchState} from "./launch";
import type {MessageText} from "./message-text";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Kind".
 */
export type Kind = "usage_limit" | "model_capacity" | "access";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RecoveryState".
 */
export type RecoveryState = "disabled" | "waiting" | "queued" | "started" | "cancelled" | "complete";
/**
 * The addressed receipt for the message send and receipt lookup routes.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DeliveryReceipt".
 */
export type DeliveryReceipt = {
  createdAt: Timestamp;
  reportRef?: DeliveryReportRef | null;
  runId: RunId;
  sessionKey: SessionKey;
  submissionId: SubmissionId;
  updatedAt: Timestamp;
  [k: string]: unknown;
} & DeliveryReceipt1;
export type DeliveryReceipt1 =
  | {
      observedInput: null;
      state: "queued";
      [k: string]: unknown;
    }
  | {
      observedInput: null;
      state: "dispatching";
      [k: string]: unknown;
    }
  | {
      observedInput: ObservedInputDto;
      state: "started";
      [k: string]: unknown;
    }
  | {
      observedInput: null;
      state: "rejected";
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DeliveryState".
 */
export type DeliveryState = "queued" | "dispatching" | "started" | "rejected";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuestionMode".
 */
export type QuestionMode = "agent" | "async";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuestionState".
 */
export type QuestionState = "pending" | "submitting" | "answered" | "closed" | "unavailable";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InterruptOutcome".
 */
export type InterruptOutcome = "interrupted" | "deferred" | "rejected" | "uncertain";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RecordedPurpose".
 */
export type RecordedPurpose = "user" | "report_feedback" | "recovery" | "thread_followup" | "publication";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RequestInputSlot".
 */
export type RequestInputSlot = "review_request" | "skill_arguments";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TerminalResult".
 */
export type TerminalResult = {
  agentSessionId: ResourceId;
  provider: ProviderId;
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
} & TerminalResult1;
export type TerminalResult1 =
  | {
      command: string;
      opened: boolean;
      state: "command";
      [k: string]: unknown;
    }
  | {
      state: "restore_checkout";
      [k: string]: unknown;
    }
  | {
      state: "configure_provider";
      [k: string]: unknown;
    }
  | {
      state: "foreground_agent";
      [k: string]: unknown;
    }
  | {
      state: "inspect_parent";
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CancelRecoveryRequest".
 */
export interface CancelRecoveryRequest {
  episodeId: ResourceId;
  expectedRevision: Revision;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CancelRecoveryResponse".
 */
export interface CancelRecoveryResponse {
  cursor: EventCursor;
  data: Episode;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Episode".
 */
export interface Episode {
  episodeId: ResourceId;
  failedTurnId: TurnId;
  kind: Kind;
  nextAttemptAt?: Timestamp | null;
  reason: string | null;
  revision: Revision;
  state: RecoveryState;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Choice".
 */
export interface Choice {
  description: string;
  label: string;
  preview?: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DeliveryReportRef".
 */
export interface DeliveryReportRef {
  currentReceiptId: ResourceId | null;
  receiptId: ResourceId;
  reportHash: ReportHash;
  [k: string]: unknown;
}
/**
 * The agent input confirmed for this submission within the addressed run/session. An agent
 * whose reply named the turn, on a version whose record carries no input ID, gives no entry.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ObservedInputDto".
 */
export interface ObservedInputDto {
  entryId?: TranscriptItemId | null;
  turnId: TurnId;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DeliveryReceiptResponse".
 */
export interface DeliveryReceiptResponse {
  cursor: EventCursor;
  data: DeliveryReceipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Form".
 */
export interface Form {
  answerable: boolean;
  answeredElsewhere?: boolean;
  blocking: boolean;
  /**
   * While an answer is being sent: the composer is free again, though the answer waits for
   * its own end.
   */
  freesComposer?: boolean;
  itemId: TranscriptItemId;
  locator?: TranscriptCursor;
  mode: QuestionMode;
  /**
   * While an answer is being sent: its carrier has not confirmed it by the moment the
   * terminal is offered beside it.
   */
  offersTerminal?: boolean;
  questions: Question[];
  requestId: ResourceId;
  runId: RunId;
  sessionKey: SessionKey;
  status: QuestionState;
  turnId: TurnId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Question".
 */
export interface Question {
  header: string;
  id: string;
  isOther: boolean;
  isSecret: boolean;
  multiSelect?: boolean;
  options: Choice[];
  question: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Forms".
 */
export interface Forms {
  available: boolean;
  items: Form[];
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InterruptReceipt".
 */
export interface InterruptReceipt {
  state: InterruptOutcome;
  turnId: TurnId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InterruptRequest".
 */
export interface InterruptRequest {
  expectedTurnId: TurnId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InterruptResponse".
 */
export interface InterruptResponse {
  cursor: EventCursor;
  data: InterruptReceipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InterruptTarget".
 */
export interface InterruptTarget {
  runId: RunId;
  sessionKey: SessionKey;
  turnId: TurnId | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "InterruptTargetResponse".
 */
export interface InterruptTargetResponse {
  cursor: EventCursor;
  data: InterruptTarget;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MessageAttachment".
 */
export interface MessageAttachment {
  currentReceiptId: ResourceId | null;
  quote: string | null;
  quoteOffset: SafeCount | null;
  receiptId: ResourceId | null;
  reportHash: ReportHash | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MessageHistoryItem".
 */
export interface MessageHistoryItem {
  agentTurnId: TurnId | null;
  attachment: MessageAttachment | null;
  createdAt: Timestamp;
  followupBatchId: ResourceId | null;
  /**
   * A message still being delivered to an agent that fetches its messages, past the time its
   * hand-over was due: the transcript draws it from then on.
   */
  held?: boolean;
  messageId: ResourceId;
  outcomeDetail: string | null;
  purpose: RecordedPurpose;
  serviceAdmitted: boolean;
  state: DeliveryState;
  submissionId: SubmissionId;
  text: string;
  transcriptItemId: TranscriptItemId | null;
  updatedAt: Timestamp;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MessageHistoryItemPage".
 */
export interface MessageHistoryItemPage {
  /**
   * @maxItems 100
   */
  items: MessageHistoryItem[];
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MessageHistoryPageResponse".
 */
export interface MessageHistoryPageResponse {
  cursor: EventCursor;
  data: MessageHistoryItemPage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuestionAnswerRequest".
 */
export interface QuestionAnswerRequest {
  answers: {
    [k: string]: Values;
  };
  itemId: TranscriptItemId;
  submissionId: SubmissionId;
  turnId: TurnId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Values".
 */
export interface Values {
  answers: string[];
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuestionAnswerResponse".
 */
export interface QuestionAnswerResponse {
  cursor: EventCursor;
  data: Form;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuestionFormsResponse".
 */
export interface QuestionFormsResponse {
  cursor: EventCursor;
  data: Forms;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RecoveryPreferences".
 */
export interface RecoveryPreferences {
  /**
   * Whether ReviewQ resumes an interrupted review by itself, for each agent that can
   * recover a lost session.
   */
  autoResume: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^[a-z0-9-]{1,32}$".
     */
    [k: string]: boolean;
  };
  revision: Revision;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RecoveryPreferencesResponse".
 */
export interface RecoveryPreferencesResponse {
  cursor: EventCursor;
  data: RecoveryPreferences;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RecoveryStateResponse".
 */
export interface RecoveryStateResponse {
  cursor: EventCursor;
  data: Episode | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RegisterSessionRequest".
 */
export interface RegisterSessionRequest {
  agentSessionId: ResourceId;
  provider: ProviderId;
  reviewId: ReviewId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RegisteredSession".
 */
export interface RegisteredSession {
  agentSessionId: ResourceId;
  cwd: string;
  leadSessionKey: SessionKey;
  provider: ProviderId;
  reviewCheckout: string | null;
  reviewId: ReviewId;
  runId: RunId;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RegisteredSessionResponse".
 */
export interface RegisteredSessionResponse {
  cursor: EventCursor;
  data: RegisteredSession;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RequestEvidence".
 */
export interface RequestEvidence {
  input: RequestInput | null;
  requestedEffort: string | null;
  requestedModel: string | null;
  skillName: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RequestInput".
 */
export interface RequestInput {
  entryId: TranscriptItemId;
  generation: TranscriptGeneration;
  slot: RequestInputSlot;
  turnId: TurnId;
  [k: string]: unknown;
}
/**
 * Confirmed run detail, with the exact lead and bounded safe session summaries.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunDetail".
 */
export interface RunDetail {
  launch: RunLaunchDetails | null;
  leadAgentSessionId: ResourceId;
  leadCwd: string;
  leadMetadata: SessionMetadata;
  leadSessionKey: SessionKey;
  requestEvidence?: RequestEvidence | null;
  reviewId: ReviewId;
  runId: RunId;
  sessions: SessionSummaryPage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunLaunchDetails".
 */
export interface RunLaunchDetails {
  context: string | null;
  invocation: Invocation;
  observedEffort: string | null;
  observedModel: string | null;
  requestedEffort: string | null;
  requestedModel: string | null;
  sourceSha: GitSha;
  state: LaunchState;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SessionMetadata".
 */
export interface SessionMetadata {
  effort: string | null;
  model: string | null;
  name: string | null;
  startedAt: Timestamp | null;
  status: string | null;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SessionSummaryPage".
 */
export interface SessionSummaryPage {
  /**
   * @maxItems 100
   */
  items: SessionSummary[];
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SessionSummary".
 */
export interface SessionSummary {
  agentSessionId: ResourceId;
  cwd: string;
  metadata: SessionMetadata;
  parentSessionKey: SessionKey | null;
  provider: ProviderId;
  sessionKey: SessionKey;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunDetailResponse".
 */
export interface RunDetailResponse {
  cursor: EventCursor;
  data: RunDetail;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveRecoveryPreferencesRequest".
 */
export interface SaveRecoveryPreferencesRequest {
  /**
   * One entry for each agent that can recover a lost session.
   */
  autoResume: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^[a-z0-9-]{1,32}$".
     */
    [k: string]: boolean;
  };
  expectedRevision: Revision;
}
/**
 * The browser body for POST /runs/{runId}/sessions/{sessionKey}/messages.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SendMessageRequest".
 */
export interface SendMessageRequest {
  submissionId: SubmissionId;
  text: MessageText;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TerminalResponse".
 */
export interface TerminalResponse {
  cursor: EventCursor;
  data: TerminalResult;
  [k: string]: unknown;
}
