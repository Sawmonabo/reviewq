/** The review list's share of the panes, in percent, before anyone drags the splitter. */
export const INITIAL_SPLIT = 50;

/** The narrowest and widest review list share the panes allow at `width` pixels. */
export function splitBounds(width: number) {
  const minimum = Math.max(24, Math.min(49, (265 / width) * 100));
  return { minimum, maximum: 100 - minimum };
}

export function clampSplit(value: number, width: number) {
  const { minimum, maximum } = splitBounds(width);
  return Math.max(minimum, Math.min(maximum, value));
}
