/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, GitSha, PageCursor, ReportHash, ResourceId, Revision, SafeCount, SubmissionId} from "./ids";
import type {MessageText} from "./message-text";
import type {PreparedTable} from "./reports/table";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Coverage".
 */
export type Coverage = "full_mr" | "selected_threads";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingConclusion".
 */
export type FindingConclusion =
  "fixed" | "clarified_withdrawn" | "superseded" | "partly_addressed" | "still_present" | "unverified";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Descriptor".
 */
export type Descriptor =
  | {
      blocking: boolean;
      details?: FindingDetails | null;
      disposition?: FindingDisposition | null;
      findingId: string;
      kind: "finding";
      severity: Severity;
      source: SourceRange;
      title: string;
      [k: string]: unknown;
    }
  | {
      checkedSha: GitSha | null;
      conclusion: FindingConclusion;
      discussionIds: ResourceId[];
      findingId: string;
      kind: "change";
      reason: string;
      [k: string]: unknown;
    }
  | {
      blocking: boolean | null;
      findingId: string;
      kind: "disposition";
      publication: Publication | null;
      reason: string;
      [k: string]: unknown;
    }
  | {
      kind: "section";
      source: SourceRange;
      title: string;
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingBasisKind".
 */
export type FindingBasisKind = "observed" | "gap";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Publication".
 */
export type Publication = "withheld" | "authorized" | "published";
/**
 * A finding's severity, most severe first.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Severity".
 */
export type Severity = "P0" | "P1" | "P2" | "P3";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TableColumn".
 */
export type TableColumn = "default" | "left" | "center" | "right";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisplayBlockKind".
 */
export type DisplayBlockKind = "paragraph" | "heading" | "block_quote" | "code" | "list" | "rule" | "table";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisplayFallback".
 */
export type DisplayFallback =
  | "document_budget"
  | "parser_budget"
  | "document_context"
  | "layout_budget"
  | "unsupported_source"
  | "invalid_boundary"
  | "parser_failed"
  | "cache_unavailable";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisplayResult".
 */
export type DisplayResult =
  | {
      /**
       * @minItems 1
       * @maxItems 32
       */
      blocks: [DisplayBlock, ...DisplayBlock[]];
      layout?: DisplayLayout | null;
      nextCursor: PageCursor | null;
      previousCursor: PageCursor | null;
      state: "ready";
      totalBlocks: SafeCount;
      [k: string]: unknown;
    }
  | {
      state: "building";
      [k: string]: unknown;
    }
  | {
      reason: DisplayFallback;
      state: "fallback";
      [k: string]: unknown;
    };
/**
 * A report finding ID: `F-` and the finding's number, written with at least two digits and
 * no other leading zero, such as `F-01` or `F-100`.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingId".
 */
export type FindingId = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "OffsetUnit".
 */
export type OffsetUnit = "unicode_codepoints";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuoteResolution".
 */
export type QuoteResolution =
  | {
      state: "missing";
      [k: string]: unknown;
    }
  | {
      state: "ambiguous";
      [k: string]: unknown;
    }
  | {
      length: SafeCount;
      offset: SafeCount;
      state: "unique";
      unit: OffsetUnit;
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportDeliveryState".
 */
export type ReportDeliveryState = "failed" | "saved";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Verdict".
 */
export type Verdict = "approve" | "request_changes" | "blocked" | "not_specified";
/**
 * What a finding card in the Findings panel shows beside its title and badges. The rest of
 * the finding is in the report text at the descriptor's `source`.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingDetails".
 */
export interface FindingDetails {
  consequence: string;
  evidence: FindingBasis;
  locations: FindingLocation[];
  [k: string]: unknown;
}
/**
 * What the agent confirmed (`observed`) or could not verify (`gap`).
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingBasis".
 */
export interface FindingBasis {
  kind: FindingBasisKind;
  text: string;
}
/**
 * A file a finding points at, with an optional 1-based line.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingLocation".
 */
export interface FindingLocation {
  line?: number | null;
  path: string;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FindingDisposition".
 */
export interface FindingDisposition {
  blocking: boolean | null;
  publication: Publication | null;
  reason: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SourceRange".
 */
export interface SourceRange {
  length: SafeCount;
  offset: SafeCount;
  sha256: ReportHash;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisplayBlock".
 */
export interface DisplayBlock {
  byteEnd: SafeCount;
  byteStart: SafeCount;
  display?: DocumentDisplay | null;
  headingLevel: SafeCount | null;
  kind: DisplayBlockKind;
  markdown: string;
  scalarStart: SafeCount;
  utf16Start: SafeCount;
  [k: string]: unknown;
}
/**
 * Optional derivatives of the accompanying verified Markdown.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DocumentDisplay".
 */
export interface DocumentDisplay {
  /**
   * @maxItems 8
   */
  drawings?:
    | []
    | [DrawingHint]
    | [DrawingHint, DrawingHint]
    | [DrawingHint, DrawingHint, DrawingHint]
    | [DrawingHint, DrawingHint, DrawingHint, DrawingHint]
    | [DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint]
    | [DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint]
    | [DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint]
    | [DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint, DrawingHint];
  table?: PreparedTable | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DrawingHint".
 */
export interface DrawingHint {
  font: ReportHash;
  recipe: string;
  reference: PageCursor;
  sourceSha256: ReportHash;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisplayLayout".
 */
export interface DisplayLayout {
  /**
   * @minItems 1
   * @maxItems 512
   */
  blocks: [DisplayLayoutBlock, ...DisplayLayoutBlock[]];
  byteLength: SafeCount;
  scalarLength: SafeCount;
  utf16Length: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisplayLayoutBlock".
 */
export interface DisplayLayoutBlock {
  byteEnd: SafeCount;
  byteStart: SafeCount;
  /**
   * On a finding card's card line or Location field in a report: its leading Markdown,
   * the whole card line, or the field through its first location.
   */
  cardMarkdown?: string | null;
  headingLevel?: SafeCount | null;
  headingMarkdown?: string | null;
  kind: DisplayBlockKind;
  scalarStart: SafeCount;
  utf16Start: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DispositionPatch".
 */
export interface DispositionPatch {
  blocking?: boolean | null;
  publication?: Publication | null;
  reason: string;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DispositionReceipt".
 */
export interface DispositionReceipt {
  finding: Descriptor;
  receiptId: ResourceId;
  userDispositionVersion: Revision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "QuoteRef".
 */
export interface QuoteRef {
  length: SafeCount;
  offset: SafeCount;
  unit: OffsetUnit;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportContext".
 */
export interface ReportContext {
  baseReport: ReportReference | null;
  /**
   * @maxItems 100
   */
  items: Descriptor[];
  nextCursor: PageCursor | null;
  userDispositionVersion: Revision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportReference".
 */
export interface ReportReference {
  receiptId: ResourceId;
  sha256: ReportHash;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportContextResponse".
 */
export interface ReportContextResponse {
  cursor: EventCursor;
  data: ReportContext;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportDelivery".
 */
export interface ReportDelivery {
  reason: string | null;
  receiptId: ResourceId | null;
  state: ReportDeliveryState;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportDispositionRequest".
 */
export interface ReportDispositionRequest {
  disposition: DispositionPatch;
  expectedVersion: Revision;
  findingId: FindingId;
  receiptId: ResourceId;
  submissionId: SubmissionId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportDispositionResponse".
 */
export interface ReportDispositionResponse {
  cursor: EventCursor;
  data: DispositionReceipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportFeedbackRequest".
 */
export interface ReportFeedbackRequest {
  quote: string;
  quoteRef?: QuoteRef | null;
  receiptId: ResourceId;
  reportHash: ReportHash;
  submissionId: SubmissionId;
  text: MessageText;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportHistory".
 */
export interface ReportHistory {
  currentReceiptId: ResourceId | null;
  delivery: ReportDelivery | null;
  /**
   * @maxItems 100
   */
  items: ReportSummary[];
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportSummary".
 */
export interface ReportSummary {
  attentionReceiptId: ResourceId;
  byteLength: SafeCount;
  changeCount: SafeCount;
  coverage: Coverage;
  coverageSourceSha: GitSha | null;
  coverageTargetSha: GitSha | null;
  findingCount: SafeCount;
  fullMrReviewedSha: GitSha | null;
  lineCount: SafeCount;
  maxLineBytes: SafeCount;
  parentReceiptId: ResourceId | null;
  publishedAt: Timestamp;
  receiptId: ResourceId;
  reviewedSha: GitSha | null;
  revisionReason: string | null;
  sha256: ReportHash;
  totalCodePoints: SafeCount;
  verdict: Verdict;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportHistoryResponse".
 */
export interface ReportHistoryResponse {
  cursor: EventCursor;
  data: ReportHistory;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportQuoteResolveRequest".
 */
export interface ReportQuoteResolveRequest {
  sha256: ReportHash;
  text: MessageText;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportQuoteResolveResponse".
 */
export interface ReportQuoteResolveResponse {
  cursor: EventCursor;
  data: ResolvedQuote;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResolvedQuote".
 */
export interface ResolvedQuote {
  receiptId: ResourceId;
  result: QuoteResolution;
  sha256: ReportHash;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportSection".
 */
export interface ReportSection {
  nextOffset: SafeCount | null;
  offset: SafeCount;
  offsetUnit: OffsetUnit;
  receiptId: ResourceId;
  sha256: ReportHash;
  text: string;
  totalCodePoints: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportSectionResponse".
 */
export interface ReportSectionResponse {
  cursor: EventCursor;
  data: ReportSection;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportView".
 */
export interface ReportView {
  delivery: ReportDelivery | null;
  display?: DocumentDisplay | null;
  markdown?: string | null;
  report: ReportSummary | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportViewResponse".
 */
export interface ReportViewResponse {
  cursor: EventCursor;
  data: ReportView;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportViewedRequest".
 */
export interface ReportViewedRequest {
  receiptId: ResourceId;
  renderedBatchId?: ResourceId | null;
  submissionId: SubmissionId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportViewedResponse".
 */
export interface ReportViewedResponse {
  cursor: EventCursor;
  data: ViewedReceipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ViewedReceipt".
 */
export interface ViewedReceipt {
  previousReceiptId: ResourceId | null;
  receiptId: ResourceId;
  renderedBatchId: ResourceId | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportWindow".
 */
export interface ReportWindow {
  indexFormat: SafeCount;
  report: ReportSummary;
  result: DisplayResult;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportWindowResponse".
 */
export interface ReportWindowResponse {
  cursor: EventCursor;
  data: ReportWindow;
  [k: string]: unknown;
}
