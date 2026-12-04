/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {
  EventCursor,
  ReportHash,
  ResourceId,
  RunId,
  SafeCount,
  SessionKey,
  TranscriptCursor,
  TranscriptGeneration,
  TranscriptItemId,
  TurnId
} from "./ids";
import type {DisplayBlock, DisplayFallback, DocumentDisplay} from "./reports";
import type {TablePage} from "./reports/table";
import type {Question} from "./sessions";
import type {Timestamp} from "./timestamp";

/**
 * Ordered visible blocks from the selected agent conversation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPart".
 */
export type TranscriptPart =
  | {
      contentRef?: TranscriptCursor | null;
      display?: DocumentDisplay | null;
      index?: SafeCount;
      kind: "user_prompt";
      text: TranscriptText;
      textBytes?: SafeCount | null;
      [k: string]: unknown;
    }
  | {
      contentRef?: TranscriptCursor | null;
      display?: DocumentDisplay | null;
      index?: SafeCount;
      kind: "assistant_text";
      text: TranscriptText;
      textBytes?: SafeCount | null;
      [k: string]: unknown;
    }
  | {
      callId: TranscriptItemId;
      contentRef: TranscriptCursor | null;
      /**
       * The call's main argument, such as its command, path or query, cut short.
       */
      detail?: string;
      index?: SafeCount;
      kind: "tool_call";
      label: string;
      name: string;
      state: TranscriptToolState;
      text: TranscriptText;
      toolKind: ToolKind;
      [k: string]: unknown;
    }
  | {
      callId: TranscriptItemId;
      contentRef: TranscriptCursor | null;
      detail?: string;
      index?: SafeCount;
      kind: "tool_result";
      label?: string;
      /**
       * The call's tool, label, kind and detail, sent only when the call's own part is not
       * on the same page.
       */
      name?: string;
      state: TranscriptToolState;
      text: TranscriptText;
      toolKind?: ToolKind;
      [k: string]: unknown;
    }
  | {
      contentRef: TranscriptCursor | null;
      display?: DocumentDisplay | null;
      index?: SafeCount;
      kind: "plan";
      text: TranscriptText;
      textBytes?: SafeCount | null;
      [k: string]: unknown;
    }
  | {
      contentRef: TranscriptCursor | null;
      display?: DocumentDisplay | null;
      index?: SafeCount;
      kind: "assignment";
      text: TranscriptText;
      textBytes?: SafeCount | null;
      [k: string]: unknown;
    }
  | {
      /**
       * The recorded answers, by question ID, for each question that has any.
       */
      answers?: {
        [k: string]: RecordedAnswer;
      };
      index?: SafeCount;
      kind: "user_question";
      questions: Question[];
      requestId: ResourceId;
      status?: TranscriptQuestionStatus;
      [k: string]: unknown;
    };
/**
 * Visible text bounded by its exact decoded UTF-8 byte length.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptText".
 */
export type TranscriptText = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptToolState".
 */
export type TranscriptToolState = "running" | "completed" | "failed" | "unknown";
/**
 * What a tool call does, which sets how it is drawn.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ToolKind".
 */
export type ToolKind =
  | "command"
  | "read"
  | "search"
  | "edit"
  | "web"
  | "image"
  | "agent"
  | "message"
  | "plan"
  | "question"
  | "plugin"
  | "other";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptQuestionStatus".
 */
export type TranscriptQuestionStatus = "answered" | "closed";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PlanTaskStatus".
 */
export type PlanTaskStatus = "pending" | "in_progress" | "completed";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptAvailability".
 */
export type TranscriptAvailability = "available" | "partial" | "unavailable";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptDocumentResult".
 */
export type TranscriptDocumentResult =
  | {
      /**
       * @minItems 1
       * @maxItems 32
       */
      blocks: [DisplayBlock, ...DisplayBlock[]];
      state: "ready";
      [k: string]: unknown;
    }
  | {
      page: TablePage;
      state: "table";
      [k: string]: unknown;
    }
  | {
      canonical?: boolean | null;
      display?: DocumentDisplay | null;
      markdown: TranscriptText;
      reason: DisplayFallback;
      state: "source";
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptNavigation".
 */
export type TranscriptNavigation = {
  availability: TranscriptAvailability;
  complete: boolean;
  generation: TranscriptGeneration;
  reset: boolean;
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
} & TranscriptNavigation1;
export type TranscriptNavigation1 =
  | {
      groups: PromptGroup[];
      kind: "overview";
      nextWindowCursor?: TranscriptCursor;
      total: SafeCount;
      [k: string]: unknown;
    }
  | {
      items: PromptPreview[];
      kind: "previews";
      nextCursor: TranscriptCursor | null;
      [k: string]: unknown;
    };
/**
 * The history HTTP envelope, available as checked JSON bytes.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPageResponse".
 */
export type TranscriptPageResponse = Success;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchDocumentMode".
 */
export type TranscriptSearchDocumentMode = "window" | "canonical" | "table_body" | "source" | "scanned";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ChildResultFailure".
 */
export interface ChildResultFailure {
  completedAt: Timestamp;
  followedByLeadReport: boolean;
  turnId: TurnId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PlanItem".
 */
export interface PlanItem {
  entryId: TranscriptItemId;
  part: TranscriptPart;
  [k: string]: unknown;
}
/**
 * A question's recorded answers: the options marked chosen, and the answers shown as written.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RecordedAnswer".
 */
export interface RecordedAnswer {
  chosen: string[];
  written: string[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PlanTask".
 */
export interface PlanTask {
  id: string;
  status: PlanTaskStatus;
  title: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PromptGroup".
 */
export interface PromptGroup {
  cursor: TranscriptCursor;
  first: SafeCount;
  last: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PromptPreview".
 */
export interface PromptPreview {
  entryId: TranscriptItemId;
  locator: TranscriptCursor;
  ordinal: SafeCount;
  text: TranscriptText;
  timestamp: Timestamp | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Success".
 */
export interface Success {
  cursor: EventCursor;
  data: TranscriptPage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPage".
 */
export interface TranscriptPage {
  availability: TranscriptAvailability;
  generation: TranscriptGeneration;
  /**
   * @maxItems 100
   */
  items: TranscriptItem[];
  nextCursor: TranscriptCursor | null;
  previousCursor: TranscriptCursor | null;
  reset: boolean;
  retryAfterMs?: SafeCount;
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
}
/**
 * A visible transcript item. Provider timestamps can be unknown.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptItem".
 */
export interface TranscriptItem {
  contentRef?: TranscriptCursor;
  entryId: TranscriptItemId;
  messageId?: ResourceId;
  parts: TranscriptPart[];
  partsCursor?: TranscriptCursor;
  /**
   * The entry's locator while a tool result it holds waits for its call's position: a page
   * read around the entry with it shows the result once the position is stored.
   */
  pendingLocator?: TranscriptCursor;
  textBytes?: SafeCount;
  timestamp: Timestamp | null;
  turnId: TurnId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptContent".
 */
export interface TranscriptContent {
  availability: TranscriptAvailability;
  complete: boolean;
  display?: DocumentDisplay | null;
  entryId: TranscriptItemId;
  generation: TranscriptGeneration;
  nextCursor: TranscriptCursor | null;
  offset: SafeCount;
  reset: boolean;
  runId: RunId;
  sessionKey: SessionKey;
  text: TranscriptText;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptContentResponse".
 */
export interface TranscriptContentResponse {
  cursor: EventCursor;
  data: TranscriptContent;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptDocument".
 */
export interface TranscriptDocument {
  byteEnd: SafeCount;
  byteLength: SafeCount;
  byteStart: SafeCount;
  entryId: TranscriptItemId;
  generation: TranscriptGeneration;
  indexFormat: SafeCount;
  nextByte: SafeCount | null;
  previousByte: SafeCount | null;
  result: TranscriptDocumentResult;
  runId: RunId;
  sessionKey: SessionKey;
  sha256: ReportHash;
  tableStart?: SafeCount | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptDocumentResponse".
 */
export interface TranscriptDocumentResponse {
  cursor: EventCursor;
  data: TranscriptDocument;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptNavigationResponse".
 */
export interface TranscriptNavigationResponse {
  cursor: EventCursor;
  data: TranscriptNavigation;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPartPage".
 */
export interface TranscriptPartPage {
  entryId: TranscriptItemId;
  nextCursor: TranscriptCursor | null;
  parts: TranscriptPart[];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPartPageResponse".
 */
export interface TranscriptPartPageResponse {
  cursor: EventCursor;
  data: TranscriptPartPage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPlan".
 */
export interface TranscriptPlan {
  availability: TranscriptAvailability;
  /**
   * The agent's note above its tasks, when the plan was read from its text.
   */
  explanation?: string;
  generation: TranscriptGeneration;
  plan: PlanItem | null;
  runId: RunId;
  sessionKey: SessionKey;
  tasks?: PlanTask[];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptPlanResponse".
 */
export interface TranscriptPlanResponse {
  cursor: EventCursor;
  data: TranscriptPlan;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptResult".
 */
export interface TranscriptResult {
  availability: TranscriptAvailability;
  entry: TranscriptItem | null;
  failure?: ChildResultFailure | null;
  generation: TranscriptGeneration | null;
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptResultResponse".
 */
export interface TranscriptResultResponse {
  cursor: EventCursor;
  data: TranscriptResult;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchDestination".
 */
export interface TranscriptSearchDestination {
  contentCursor: TranscriptCursor | null;
  contentRef: TranscriptCursor;
  document?: TranscriptSearchDocument | null;
  endUtf16: SafeCount;
  entryId: TranscriptItemId;
  generation: TranscriptGeneration;
  index: SafeCount | null;
  locator: TranscriptCursor;
  markdown: boolean;
  matched: TranscriptText;
  offset: SafeCount;
  ordinal: SafeCount;
  outputBytes?: SafeCount | null;
  partsCursor: TranscriptCursor | null;
  runId: RunId;
  sessionKey: SessionKey;
  startUtf16: SafeCount;
  toolCallId: TranscriptItemId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchDocument".
 */
export interface TranscriptSearchDocument {
  byteStart: SafeCount;
  mode: TranscriptSearchDocumentMode;
  /**
   * For a scanned hit: the window after the cut it crosses, where `endUtf16` counts.
   */
  nextWindowStart?: SafeCount | null;
  sha256: ReportHash;
  sourceEnd?: SafeCount | null;
  /**
   * For a scanned hit: its source bytes, where its window's text has pieces.
   */
  sourceStart?: SafeCount | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchDestinationResponse".
 */
export interface TranscriptSearchDestinationResponse {
  cursor: EventCursor;
  data: TranscriptSearchDestination;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchHit".
 */
export interface TranscriptSearchHit {
  after: TranscriptText;
  afterCursor: TranscriptCursor;
  before: TranscriptText;
  beforeCursor: TranscriptCursor;
  entryId: TranscriptItemId;
  hit: TranscriptCursor;
  matched: TranscriptText;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchPage".
 */
export interface TranscriptSearchPage {
  availability: TranscriptAvailability;
  generation: TranscriptGeneration | null;
  /**
   * @maxItems 16
   */
  hits:
    | []
    | [TranscriptSearchHit]
    | [TranscriptSearchHit, TranscriptSearchHit]
    | [TranscriptSearchHit, TranscriptSearchHit, TranscriptSearchHit]
    | [TranscriptSearchHit, TranscriptSearchHit, TranscriptSearchHit, TranscriptSearchHit]
    | [TranscriptSearchHit, TranscriptSearchHit, TranscriptSearchHit, TranscriptSearchHit, TranscriptSearchHit]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ]
    | [
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit,
        TranscriptSearchHit
      ];
  nextCursor: TranscriptCursor | null;
  runId: RunId;
  sessionKey: SessionKey;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptSearchResponse".
 */
export interface TranscriptSearchResponse {
  cursor: EventCursor;
  data: TranscriptSearchPage;
  [k: string]: unknown;
}
