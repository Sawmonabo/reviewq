/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, ReportHash, SafeCount} from "./ids";

/**
 * A block open at a window's start that the window before also holds, from the outermost.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownContainer".
 */
export type MarkdownContainer = "quote" | "list" | "item" | "code" | "html" | "table" | "paragraph" | "footnote";
/**
 * Every window of a text the browser holds and posted, without the text.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownCuts".
 */
export interface MarkdownCuts {
  definitions: MarkdownDefinition[];
  windows: MarkdownWindow[];
  [k: string]: unknown;
}
/**
 * The first definition of a label the scan passed, written as one definition line.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownDefinition".
 */
export interface MarkdownDefinition {
  label: string;
  markdown: string;
  [k: string]: unknown;
}
/**
 * One window of a text the service cut. Its starts are counted from the text's start in
 * bytes, code points and UTF-16 units; its ends in bytes and UTF-16 units.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownWindow".
 */
export interface MarkdownWindow {
  byteEnd: SafeCount;
  byteStart: SafeCount;
  /**
   * Lines the reader parses ahead of the window's text so the blocks open at its start
   * read as they do in the whole text. What they draw is dropped.
   */
  context: string;
  /**
   * Each link definition the window holds, and whether a reference to its label is known.
   */
  definitions: MarkdownDefinitionUse[];
  /**
   * What the scan has learned so far, past the window, about the blocks open at its start
   * or its end: a list that turns loose, a paragraph that turns into a heading, a table's
   * column widths.
   */
  facts: MarkdownFact[];
  /**
   * Each footnote the window calls, with its number.
   */
  footnotes: MarkdownFootnote[];
  /**
   * Footnotes numbered before the window.
   */
  footnotesBefore: SafeCount;
  /**
   * Whether the window's start is a cut taken because no other cut fell within two
   * windows. The reader checks every cut; this one never ends a run drawn as source.
   */
  forced: boolean;
  /**
   * The next window's first line, for the reader's check of the cut at this window's end;
   * absent on the text's last window.
   */
  nextLine?: MarkdownNextLine | null;
  /**
   * The blocks open at the window's start, which continue the window before's.
   */
  open: MarkdownContainer[];
  /**
   * The byte where each block of `open` starts, which names it in `facts`.
   */
  openStarts: SafeCount[];
  scalarStart: SafeCount;
  /**
   * The window's text; absent where the browser holds the text and slices it itself.
   */
  text?: string | null;
  utf16End: SafeCount;
  utf16Start: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownDefinitionUse".
 */
export interface MarkdownDefinitionUse {
  label: string;
  referenced: boolean;
  [k: string]: unknown;
}
/**
 * A late fact about the block that starts at `start`.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownFact".
 */
export interface MarkdownFact {
  /**
   * A paragraph whose last line is followed by a setext underline: the heading's level.
   */
  headingLevel?: number | null;
  /**
   * A list with a blank line between its items somewhere.
   */
  loose: boolean;
  start: SafeCount;
  /**
   * A table's column widths in characters, by the rule of a table page, over the table's
   * first window.
   */
  widths: number[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownFootnote".
 */
export interface MarkdownFootnote {
  label: string;
  number: SafeCount;
  [k: string]: unknown;
}
/**
 * The next window's first line, cut at that window's end, with that window's context lines.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownNextLine".
 */
export interface MarkdownNextLine {
  byteEnd: SafeCount;
  context: string;
  text?: string | null;
  utf16End: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownCutsResponse".
 */
export interface MarkdownCutsResponse {
  cursor: EventCursor;
  data: MarkdownCuts;
  [k: string]: unknown;
}
/**
 * Windows of a transcript's text around one byte, read through the scan the service keeps
 * for that text.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownScan".
 */
export interface MarkdownScan {
  byteLength: SafeCount;
  complete: boolean;
  /**
   * How many definitions the browser holds once it has these.
   */
  definitionCount: SafeCount;
  /**
   * The definitions passed after the count the browser holds.
   */
  definitions: MarkdownDefinition[];
  /**
   * How far the scan has cut the text. With no windows, the asked byte is past it and the
   * browser asks again.
   */
  scannedTo: SafeCount;
  sha256: ReportHash;
  windows: MarkdownWindow[];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MarkdownScanResponse".
 */
export interface MarkdownScanResponse {
  cursor: EventCursor;
  data: MarkdownScan;
  [k: string]: unknown;
}
