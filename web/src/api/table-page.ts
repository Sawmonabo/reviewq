import { byteLength } from "./bounded-bytes";
import type { TablePage } from "./generated/reports/table";

export function validateTablePage(page: TablePage, sourceBytes: number) {
  if (
    page.rowCount < 1 ||
    page.rowCount > 48 ||
    page.firstRow + page.rowCount > page.totalRows ||
    page.headerInSource !== (page.firstRow === 0) ||
    page.widths.some((width) => width < 8 || width > 56) ||
    byteLength(page.header) > 4 * 1024 ||
    !page.header.endsWith("\n") ||
    page.header.split("\n").length !== 3 ||
    sourceBytes > 36 * 1024 ||
    byteLength(page.markdown) !== sourceBytes ||
    (page.headerInSource && !page.markdown.startsWith(page.header))
  )
    throw new Error("The original table range is invalid.");
}
