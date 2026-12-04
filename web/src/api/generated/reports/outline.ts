/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, ReportHash, SafeCount} from "../ids";
import type {MarkdownDefinition, MarkdownWindow} from "../markdown";
import type {DisplayBlockKind} from "../reports";

/**
 * The rows of a report's outline after the asked row.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportOutline".
 */
export interface ReportOutline {
  byteLength: SafeCount;
  /**
   * The report's link definitions, on the first reply.
   */
  definitions: MarkdownDefinition[];
  /**
   * The row the next reply starts at, when the outline goes on.
   */
  nextRow?: SafeCount | null;
  rows: ReportOutlineRow[];
  sha256: ReportHash;
  [k: string]: unknown;
}
/**
 * One row of a report's outline: a heading, a card line or Location field, a table, or a run
 * of other blocks. Its window gives its starts, end, context lines, edges and labels, without
 * its text.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportOutlineRow".
 */
export interface ReportOutlineRow {
  /**
   * A finding card's card line, or its Location field through its first location.
   */
  cardMarkdown?: string | null;
  headingLevel?: SafeCount | null;
  /**
   * A heading of level 1 to 3 as written, when it fits the outline.
   */
  headingMarkdown?: string | null;
  kind: DisplayBlockKind;
  window: MarkdownWindow;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportOutlineResponse".
 */
export interface ReportOutlineResponse {
  cursor: EventCursor;
  data: ReportOutline;
  [k: string]: unknown;
}
/**
 * The bytes of a report from one byte to another, as Markdown.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportScanText".
 */
export interface ReportScanText {
  markdown: string;
  sha256: ReportHash;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportScanTextResponse".
 */
export interface ReportScanTextResponse {
  cursor: EventCursor;
  data: ReportScanText;
  [k: string]: unknown;
}
