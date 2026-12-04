import type { ReportSummary } from "../../../api/generated/reports";
import { providers } from "../../../api/providers";
import { reportContext, reportView, reportWindow } from "../../../api/reports";
import { parseSettledMarkdown } from "../../../components/markdown/settled";
import type { readBookmark } from "./report-position";
import {
  canWindowReport,
  indexedDocument,
  reportMarkdown,
  scannedDocument,
  wholeDocument,
} from "./report-reader";
import type { AcceptedFindingChange } from "./report-structure";

/**
 * Reads a report for the reader: a window around the saved position when the report can be
 * windowed, otherwise the whole document, with its recorded finding outcomes. A report past the
 * reader's limits, or that its whole parse refuses, is read through its outline; after a failed
 * read of that kind, `full` gives none.
 */
export async function loadReport(
  runId: string,
  report: ReportSummary,
  base: string | undefined,
  position: ReturnType<typeof readBookmark>,
  full: boolean,
  signal: AbortSignal,
  admitted: boolean,
) {
  // The Git hosting service's report column, lowercased as the reader compares table headings.
  const gitHostingColumns = [providers().gitHosting.reportColumn.toLowerCase()];
  const eligible = !full && canWindowReport(report);
  const recorded = report.changeCount
    ? acceptedChanges(runId, report, signal)
        .then((changes) => ({ changes, error: false }))
        .catch(() => {
          signal.throwIfAborted();
          return { changes: undefined, error: true };
        })
    : Promise.resolve({ changes: undefined, error: false });
  const scanned = async (changes: Awaited<typeof recorded>["changes"]) =>
    full
      ? undefined
      : scannedDocument(runId, report, gitHostingColumns, changes, base, signal).catch(() => {
          signal.throwIfAborted();
          return undefined;
        });
  if (!admitted) {
    const outcomes = await recorded;
    const read = await scanned(outcomes.changes);
    return {
      cursor: read?.cursor ?? "",
      data: { reader: read?.document, formattingFailure: false, outcomeError: outcomes.error },
    };
  }
  const [outcomes, entry] = await Promise.all([
    recorded,
    eligible
      ? reportWindow(runId, report, signal, {
          layout: true,
          ...(position?.byte !== undefined && { byteOffset: position.byte }),
        })
          .then((result) => ({ window: result.data.result, cursor: result.cursor }))
          .catch(() => {
            signal.throwIfAborted();
            return undefined;
          })
      : reportView(runId, signal, report.receiptId, "markdown").then((result) => ({
          body: result.data,
          cursor: result.cursor,
        })),
  ]);
  signal.throwIfAborted();
  if (entry && "window" in entry && entry.window.state === "ready" && entry.window.layout) {
    let indexed;
    try {
      indexed = indexedDocument(
        runId,
        report,
        entry.window,
        gitHostingColumns,
        outcomes.changes,
        base,
        position?.offset,
      );
    } catch {
      signal.throwIfAborted();
    }
    if (indexed) {
      return {
        cursor: entry.cursor,
        data: {
          reader: indexed,
          formattingFailure: false,
          outcomeError: outcomes.error,
        },
      };
    }
  }
  const response =
    entry && "body" in entry
      ? { cursor: entry.cursor, data: entry.body }
      : await reportView(runId, signal, report.receiptId, "markdown");
  signal.throwIfAborted();
  const markdown =
    response.data.report?.sha256 === report.sha256 ? response.data.markdown : undefined;
  let tree;
  try {
    if (typeof markdown === "string")
      tree = parseSettledMarkdown(
        markdown,
        [{ markdown, table: response.data.display?.table }],
        base,
        reportMarkdown,
      );
  } catch {
    tree = undefined;
  }
  const refused =
    typeof markdown === "string" && !tree ? await scanned(outcomes.changes) : undefined;
  return {
    cursor: refused?.cursor ?? response.cursor,
    data: {
      reader:
        refused?.document ??
        (tree && typeof markdown === "string"
          ? wholeDocument(
              markdown,
              tree,
              gitHostingColumns,
              outcomes.changes,
              response.data.display,
            )
          : undefined),
      formattingFailure: typeof markdown === "string" && !tree && !refused,
      outcomeError: outcomes.error,
    },
  };
}

// Reads every outcome recorded on the report. The count must match the report's own count.
async function acceptedChanges(runId: string, report: ReportSummary, signal: AbortSignal) {
  const changes = new Map<string, AcceptedFindingChange>();
  let next: string | undefined;
  do {
    // The server halves a page until it fits the 64 KiB read; this only sets the usual size.
    const result = await reportContext(runId, report.receiptId, "changes", next, signal, 20);
    if (
      result.data.baseReport?.receiptId !== report.receiptId ||
      result.data.baseReport.sha256 !== report.sha256
    )
      throw new Error("The report changed while its outcomes were loading.");
    for (const item of result.data.items) {
      if (item.kind !== "change" || changes.has(item.findingId))
        throw new Error("The report's outcomes repeat a finding or include another kind of item.");
      changes.set(item.findingId, item);
    }
    const continuation = result.data.nextCursor;
    if (
      continuation &&
      (!result.data.items.length || continuation === next || changes.size >= report.changeCount)
    )
      throw new Error("The report's outcomes ran past their recorded count or stopped advancing.");
    next = continuation ?? undefined;
  } while (next);
  if (changes.size !== report.changeCount)
    throw new Error("The report has fewer outcomes than it records.");
  return changes;
}
