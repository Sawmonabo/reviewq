import type { ReactNode } from "react";
import type { MatchRange } from "../file-search";

/** `text` with each of `ranges` wrapped in a `mark`. */
export function Marked({
  text,
  ranges,
}: {
  readonly text: string;
  readonly ranges: readonly MatchRange[];
}) {
  let end = 0;
  const pieces: ReactNode[] = [];
  for (const [start, finish] of ranges) {
    const from = Math.max(start, end);
    if (finish <= from) continue;
    pieces.push(text.slice(end, from), <mark key={from}>{text.slice(from, finish)}</mark>);
    end = finish;
  }
  return (
    <>
      {pieces}
      {text.slice(end)}
    </>
  );
}
