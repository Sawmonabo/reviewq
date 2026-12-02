/** The Changes tab's one sticky header, which covers the top of the drawer while it is stuck. */
export const CHANGES_HEADER = ".changes-header";

/** The sticky header of the Changes tab that holds `node`. */
export function changesHeader(node: Element | null | undefined) {
  return node?.closest(".changes")?.querySelector(CHANGES_HEADER) ?? null;
}

/**
 * The first point of the view a reader can see: below the header while it covers the view,
 * otherwise the view's own top. `fallback` stands for the header's bottom when there is none.
 */
export function readingTop(
  viewTop: number,
  header: Element | null | undefined,
  fallback = viewTop,
) {
  return Math.max(viewTop, header?.getBoundingClientRect().bottom ?? fallback);
}
