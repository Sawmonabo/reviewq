/** The class of the review drawer's scrolling body. Stylesheets write the same name. */
export const DRAWER_BODY = "drawer-body";

/** The review drawer body that scrolls `node`, if `node` is inside one. */
export function drawerScroller(node: Element | null | undefined): HTMLElement | null {
  return node?.closest<HTMLElement>(`.${DRAWER_BODY}`) ?? null;
}
