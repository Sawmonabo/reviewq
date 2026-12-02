import { createContext } from "react";

/** The fold state of one group's previous-threads tables. */
export type ThreadFolds = {
  // The report offset where this group's source text starts.
  readonly start: number;
  // The report offsets of the thread tables the reader opened.
  readonly open: ReadonlySet<number>;
  readonly toggle: (table: number) => void;
};
/** The two table bodies a folded table is drawn in. */
export type ThreadFoldPart = typeof FOLD_CONTROL | typeof FOLD_SETTLED;

/**
 * The names a folded previous-threads table is drawn and read with. The reader writes them, the
 * table body draws them, the copy rule tests them, and `report.css` selects the same bytes.
 */
export const FOLD_CONTROL = "report-thread-control";
export const FOLD_SETTLED = "report-thread-settled";
export const FOLD_CELL = "report-thread-cell";
export const FOLD_OPEN = "data-open";
export const ThreadFoldContext = createContext<ThreadFolds | undefined>(undefined);
