/** The class of a patch's place while its text is not drawn yet. `changes.css` keys on it. */
export const PATCH_WAITING = "patch-waiting";
/** The class of a patch drawn as a document. */
export const PATCH_RICH = "patch-rich";
/** Set on a patch document once its rows are mounted. */
export const PATCH_PREPARED = "data-patch-prepared";
/** `pending` while a patch window moves to a requested position. */
export const SOURCE_SEEK = "data-source-seek";

/** Whether every patch inside `file` is drawn and none is still moving to a position. */
export function patchSettled(file: Element) {
  return (
    !file.querySelector(`.${PATCH_WAITING}, .${PATCH_RICH}:not([${PATCH_PREPARED}])`) &&
    !file.querySelector(`[${SOURCE_SEEK}='pending']`)
  );
}
