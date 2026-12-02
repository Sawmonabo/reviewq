import { useMemo } from "react";
import type { ReactNode } from "react";
import { ThreadFoldContext } from "./thread-folds";
import type { ThreadFolds } from "./thread-folds";

// Gives one group's table bodies the fold state. The value changes only with a fold or the
// group, so the bodies draw again only then.
export function ThreadFoldScope({
  start,
  open,
  toggle,
  children,
}: ThreadFolds & { readonly children: ReactNode }) {
  const value = useMemo(() => ({ start, open, toggle }), [start, open, toggle]);
  return <ThreadFoldContext value={value}>{children}</ThreadFoldContext>;
}
