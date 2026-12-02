/** Set on the drawer body while a requested file is being opened. */
export const FILE_NAVIGATION = "data-file-navigation";
/** Sent to the drawer body each time `FILE_NAVIGATION` is set or removed. */
export const FILE_NAVIGATION_CHANGE = "reviewq-file-navigation-change";
/** Set on the drawer body while the discussions under the files hold the reading position. */
export const READING_DISCUSSIONS = "data-reading-discussions";

/** Marks whether a file is being opened in `scroller`, and tells its listeners when that changes. */
export function setFileNavigation(scroller: Element | null, pending: boolean) {
  if (!scroller || scroller.hasAttribute(FILE_NAVIGATION) === pending) return;
  scroller.toggleAttribute(FILE_NAVIGATION, pending);
  scroller.dispatchEvent(new Event(FILE_NAVIGATION_CHANGE));
}
