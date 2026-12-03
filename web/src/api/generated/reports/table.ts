/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, ReportHash, ResourceId, SafeCount} from "../ids";
import type {TableColumn} from "../reports";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TableInline".
 */
export type TableInline =
  | {
      end: number;
      kind: "text";
      start: number;
      [k: string]: unknown;
    }
  | {
      end: number;
      kind: "code";
      start: number;
      text: string;
      [k: string]: unknown;
    }
  | {
      kind: "emphasis";
      [k: string]: unknown;
    }
  | {
      kind: "strong";
      [k: string]: unknown;
    }
  | {
      kind: "strike";
      [k: string]: unknown;
    }
  | {
      href: string;
      kind: "link";
      title: string;
      [k: string]: unknown;
    }
  | {
      kind: "close";
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportTableContent".
 */
export type ReportTableContent =
  | {
      kind: "table";
      page: TablePage;
      [k: string]: unknown;
    }
  | {
      kind: "markdown";
      markdown: string;
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PreparedTable".
 */
export interface PreparedTable {
  /**
   * @minItems 1
   * @maxItems 16
   */
  columns:
    | [TableColumn]
    | [TableColumn, TableColumn]
    | [TableColumn, TableColumn, TableColumn]
    | [TableColumn, TableColumn, TableColumn, TableColumn]
    | [TableColumn, TableColumn, TableColumn, TableColumn, TableColumn]
    | [TableColumn, TableColumn, TableColumn, TableColumn, TableColumn, TableColumn]
    | [TableColumn, TableColumn, TableColumn, TableColumn, TableColumn, TableColumn, TableColumn]
    | [TableColumn, TableColumn, TableColumn, TableColumn, TableColumn, TableColumn, TableColumn, TableColumn]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ]
    | [
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn,
        TableColumn
      ];
  encodedBytes: number;
  end: number;
  nodes: number;
  /**
   * @minItems 2
   * @maxItems 129
   */
  rows: [TableInline[][], TableInline[][], ...TableInline[][][]];
  /**
   * Half-open UTF-16 positions within the accompanying verified Markdown.
   */
  start: number;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportTable".
 */
export interface ReportTable {
  range: ReportTableRange | null;
  receiptId: ResourceId;
  sha256: ReportHash;
  tableEnd: SafeCount | null;
  tableStart: SafeCount | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportTableRange".
 */
export interface ReportTableRange {
  byteEnd: SafeCount;
  byteStart: SafeCount;
  content: ReportTableContent;
  nextByte: SafeCount | null;
  previousByte: SafeCount | null;
  scalarStart: SafeCount;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TablePage".
 */
export interface TablePage {
  firstRow: SafeCount;
  header: string;
  headerInSource: boolean;
  markdown: string;
  rowCount: SafeCount;
  totalRows: SafeCount;
  /**
   * @minItems 1
   * @maxItems 16
   */
  widths:
    | [number]
    | [number, number]
    | [number, number, number]
    | [number, number, number, number]
    | [number, number, number, number, number]
    | [number, number, number, number, number, number]
    | [number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number, number, number, number, number, number]
    | [number, number, number, number, number, number, number, number, number, number, number, number, number, number]
    | [
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number
      ]
    | [
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number,
        number
      ];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportTableResponse".
 */
export interface ReportTableResponse {
  cursor: EventCursor;
  data: ReportTable;
  [k: string]: unknown;
}
