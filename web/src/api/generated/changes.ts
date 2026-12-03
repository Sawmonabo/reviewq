/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, GitSha, NoteId, PageCursor, ReviewId, Revision, SafeCount, UserId} from "./ids";
import type {Timestamp} from "./timestamp";

/**
 * An approval rule of a merge request.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ApprovalRuleId".
 */
export type ApprovalRuleId = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ApprovalWarning".
 */
export type ApprovalWarning = "approvals_unavailable" | "rules_unavailable";
/**
 * An opaque review-bound patch revision, independent of its content hash.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchRevision".
 */
export type PatchRevision = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NoteKind".
 */
export type NoteKind = "inline" | "general" | "outdated" | "draft";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionPosition".
 */
export type DiscussionPosition = "text" | "file" | "other";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionResolution".
 */
export type DiscussionResolution = "open" | "resolved" | "comment" | "unknown";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSearchCoverage".
 */
export type PatchSearchCoverage = "reading" | "complete" | "limited";
/**
 * A file identity at a specified patch revision.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FileId".
 */
export type FileId = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchAvailability".
 */
export type PatchAvailability = "complete" | "incomplete" | "binary" | "provider_limited" | "missing";
/**
 * The strong quoted SHA-256 ETag of a complete patch.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchETag".
 */
export type PatchETag = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSide".
 */
export type PatchSide = "old" | "new";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ApprovalFacts".
 */
export interface ApprovalFacts {
  approved: boolean | null;
  approvers: Approver[];
  left: SafeCount | null;
  required: SafeCount | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Approver".
 */
export interface Approver {
  approvedAt: Timestamp | null;
  id: UserId;
  isYou: boolean | null;
  name: string | null;
  username: string | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ApprovalRule".
 */
export interface ApprovalRule {
  approved: boolean;
  approvedCount: SafeCount | null;
  id: ApprovalRuleId;
  name: string;
  required: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ApprovalView".
 */
export interface ApprovalView {
  approvals: ApprovalFacts | null;
  observedAt: Timestamp;
  personalApproval: boolean | null;
  reviewId: ReviewId;
  rules: ApprovalRule[] | null;
  sourceSha: GitSha;
  warnings: ApprovalWarning[];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ApprovalViewResponse".
 */
export interface ApprovalViewResponse {
  cursor: EventCursor;
  data: ApprovalView;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CurrentPatchRevision".
 */
export interface CurrentPatchRevision {
  reviewId: ReviewId;
  revision: PatchRevision;
  settingsRevision?: Revision | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CurrentPatchRevisionResponse".
 */
export interface CurrentPatchRevisionResponse {
  cursor: EventCursor;
  data: CurrentPatchRevision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionDestination".
 */
export interface DiscussionDestination {
  endUtf16: SafeCount;
  kind: NoteKind;
  matched: string;
  noteId: string;
  ordinal: SafeCount;
  parentDiscussionId: string | null;
  reviewId: ReviewId;
  revision: PatchRevision;
  startUtf16: SafeCount;
  thread: PatchDiscussion;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussion".
 */
export interface PatchDiscussion {
  anchor: PatchDiscussionAnchor | null;
  discussionId: string;
  notes: PatchDiscussionNote[];
  ourParticipation: boolean;
  outdated: boolean;
  resolution: DiscussionResolution;
  webUrl: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussionAnchor".
 */
export interface PatchDiscussionAnchor {
  baseSha: GitSha;
  headSha: GitSha;
  newLine: SafeCount | null;
  newPath: string;
  oldLine: SafeCount | null;
  oldPath: string;
  positionType: DiscussionPosition;
  range: PatchDiscussionRange | null;
  startSha: GitSha;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussionRange".
 */
export interface PatchDiscussionRange {
  end: PatchDiscussionLine;
  start: PatchDiscussionLine;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussionLine".
 */
export interface PatchDiscussionLine {
  newLine: SafeCount | null;
  oldLine: SafeCount | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussionNote".
 */
export interface PatchDiscussionNote {
  author: string;
  authorId: UserId | null;
  body: string;
  createdAt: Timestamp | null;
  noteId: string;
  ours: boolean;
  resolvable: boolean | null;
  resolved: boolean | null;
  resolvedBy: UserId | null;
  webUrl: string;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionDestinationResponse".
 */
export interface DiscussionDestinationResponse {
  cursor: EventCursor;
  data: DiscussionDestination;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionSearch".
 */
export interface DiscussionSearch {
  coverage: PatchSearchCoverage;
  draftsUnavailable: boolean;
  /**
   * @maxItems 100
   */
  items: DiscussionSearchMatch[];
  nextCursor: PageCursor | null;
  reviewId: ReviewId;
  revision: PatchRevision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionSearchMatch".
 */
export interface DiscussionSearchMatch {
  author: string;
  highlightEnd: SafeCount;
  highlightStart: SafeCount;
  hit: PageCursor;
  kind: NoteKind;
  line: SafeCount | null;
  path: string | null;
  snippet: string;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DiscussionSearchResponse".
 */
export interface DiscussionSearchResponse {
  cursor: EventCursor;
  data: DiscussionSearch;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussionText".
 */
export interface PatchDiscussionText {
  noteId: NoteId;
  text: string;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussions".
 */
export interface PatchDiscussions {
  /**
   * @maxItems 100
   */
  items: PatchDiscussion[];
  nextCursor: PageCursor | null;
  pageNumber: SafeCount;
  previousCursor: PageCursor | null;
  reviewId: ReviewId;
  revision: PatchRevision;
  /**
   * Optional searchable plain text from notes in this same response.
   *
   * @maxItems 64
   */
  textProjections?: PatchDiscussionText[] | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchDiscussionsResponse".
 */
export interface PatchDiscussionsResponse {
  cursor: EventCursor;
  data: PatchDiscussions;
  [k: string]: unknown;
}
/**
 * One immutable address even when another revision serves identical bytes.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchFile".
 */
export interface PatchFile {
  additions: SafeCount | null;
  availability: PatchAvailability;
  byteLength: SafeCount | null;
  created: boolean;
  deleted: boolean;
  deletions: SafeCount | null;
  fileId: FileId;
  lineCount: SafeCount | null;
  maxLineBytes: SafeCount | null;
  newPath: string;
  oldPath: string;
  patchETag: PatchETag | null;
  /**
   * Whole original text from this same verified file-page response.
   */
  preview?: string | null;
  renamed: boolean;
  reviewId: ReviewId;
  revision: PatchRevision;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchFileIndex".
 */
export interface PatchFileIndex {
  baseSha: GitSha;
  headSha: GitSha;
  /**
   * @maxItems 100
   */
  items: PatchFile[];
  nextCursor: PageCursor | null;
  pageNumber: SafeCount;
  previousCursor: PageCursor | null;
  revision: PatchRevision;
  settingsRevision?: Revision | null;
  startSha: GitSha;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchFileIndexResponse".
 */
export interface PatchFileIndexResponse {
  cursor: EventCursor;
  data: PatchFileIndex;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchPath".
 */
export interface PatchPath {
  /**
   * A lookup hint accepted by the checked patch index, not a verified patch address.
   */
  lookupKey: FileId;
  newPath: string;
  oldPath: string;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchPaths".
 */
export interface PatchPaths {
  /**
   * @maxItems 100
   */
  items: PatchPath[];
  nextCursor: PageCursor | null;
  partial: boolean;
  reviewId: ReviewId;
  revision: PatchRevision;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchPathsResponse".
 */
export interface PatchPathsResponse {
  cursor: EventCursor;
  data: PatchPaths;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSearch".
 */
export interface PatchSearch {
  coverage: PatchSearchCoverage;
  /**
   * @maxItems 100
   */
  items: PatchSearchMatch[];
  nextCursor: PageCursor | null;
  reviewId: ReviewId;
  revision: PatchRevision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSearchMatch".
 */
export interface PatchSearchMatch {
  fileId: FileId;
  highlightEnd: SafeCount;
  highlightStart: SafeCount;
  hunk: SafeCount;
  line: SafeCount;
  newPath: string;
  oldPath: string;
  patchETag: PatchETag;
  side: PatchSide;
  snippet: string;
  sourceEnd: SafeCount;
  sourceStart: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSearchResponse".
 */
export interface PatchSearchResponse {
  cursor: EventCursor;
  data: PatchSearch;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSourceCursor".
 */
export interface PatchSourceCursor {
  byte: SafeCount;
  row: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSourcePage".
 */
export interface PatchSourcePage {
  baseSha: GitSha;
  fileId: FileId;
  headSha: GitSha;
  next: PatchSourceCursor | null;
  patchETag: PatchETag;
  reviewId: ReviewId;
  revision: PatchRevision;
  /**
   * @maxItems 128
   */
  rows: PatchSourceRow[];
  startSha: GitSha;
  totalBytes: SafeCount;
  totalRows: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSourceRow".
 */
export interface PatchSourceRow {
  hunk: SafeCount | null;
  newLine: SafeCount | null;
  oldLine: SafeCount | null;
  row: SafeCount;
  rowEnd: SafeCount;
  /**
   * The complete row's original half-open byte range.
   */
  rowStart: SafeCount;
  sourceEnd: SafeCount;
  /**
   * The returned fragment's original half-open byte range.
   */
  sourceStart: SafeCount;
  text: string;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PatchSourceResponse".
 */
export interface PatchSourceResponse {
  cursor: EventCursor;
  data: PatchSourcePage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SelectedPatch".
 */
export interface SelectedPatch {
  file: PatchFile;
  nextCursor: PageCursor | null;
  ordinal: SafeCount;
  previousCursor: PageCursor | null;
  settingsRevision: Revision;
  /**
   * Exact original UTF-8 when the selected complete patch fits the inline limit.
   */
  text: string | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SelectedPatchResponse".
 */
export interface SelectedPatchResponse {
  cursor: EventCursor;
  data: SelectedPatch;
  [k: string]: unknown;
}
