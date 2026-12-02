import type { DiscussionDestination } from "../../../api/generated";
import { domRange, revealAcross, revealDetails } from "../../../components/markdown/reading-range";

/**
 * Where a selected note's matched text stands: its note is not drawn yet, the drawn note no
 * longer holds the text, or the text was found and revealed.
 */
type NoteMatch =
  | { readonly kind: "not_drawn" }
  | { readonly kind: "gone" }
  | { readonly kind: "found"; readonly article: HTMLElement; readonly range: Range };

const highlightName = "reviewq-discussion-match";
const NOT_DRAWN: NoteMatch = { kind: "not_drawn" };
const GONE: NoteMatch = { kind: "gone" };

export function noteMatch(root: HTMLElement, note: DiscussionDestination): NoteMatch {
  const article = root.querySelector<HTMLElement>(
    `[data-selected-note="${CSS.escape(note.noteId)}"]`,
  );
  const body = article?.querySelector<HTMLElement>(":scope > .prose");
  const range = body && domRange(body, { ...note, markdown: true });
  if (!article || !body) return NOT_DRAWN;
  if (!range) return GONE;
  revealDetails(range.startContainer, body);
  revealDetails(range.endContainer, body);
  if (!revealAcross(range, body)) return GONE;
  return { kind: "found", article, range };
}

export function highlightNote(range?: Range) {
  if (typeof CSS.highlights === "undefined" || typeof Highlight === "undefined") return;
  if (range) CSS.highlights.set(highlightName, new Highlight(range));
  else CSS.highlights.delete(highlightName);
}
