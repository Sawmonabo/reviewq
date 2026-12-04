/**
 * The switch: the source byte under the top edge of the reader's scroller and its inset from
 * that edge, read before a change above the view and placed again after it, before paint.
 * Each drawn block carries `data-byte`, the byte it starts at; a block of text shown as
 * written also carries `data-source`, so a byte inside it is placed by its own text.
 */
export type ReadingPoint = { readonly byte: number; readonly inset: number };

const SCROLLERS = ".timeline-viewport, .drawer-body";
const encoder = new TextEncoder();

/** Whether the page can read the point under the view's top edge, which the switch keeps. */
export function canSwitch() {
  return typeof document.caretPositionFromPoint === "function";
}

/** The point to keep, or `undefined` when the page cannot read one and so keeps its view. */
export function readingPoint(root: HTMLElement): ReadingPoint | undefined {
  const scroller = root.closest<HTMLElement>(SCROLLERS);
  if (!scroller || !canSwitch()) return;
  const edge = scroller.getBoundingClientRect().top;
  const box = root.getBoundingClientRect();
  if (box.bottom <= edge) return;
  const y = Math.max(edge, box.top) + 1;
  const caret = document.caretPositionFromPoint(box.left + 8, y);
  const node = caret?.offsetNode;
  const element = node instanceof Element ? node : node?.parentElement;
  const block = element?.closest<HTMLElement>("[data-byte]") ?? lastAbove(root, y);
  if (!block || !root.contains(block)) return;
  const top = block.getBoundingClientRect().top;
  if (caret && block.dataset.source !== undefined && block.contains(caret.offsetNode)) {
    const range = document.createRange();
    range.setStart(block, 0);
    range.setEnd(caret.offsetNode, caret.offset);
    const line = caret.getClientRect()?.top ?? top;
    return {
      byte: Number(block.dataset.byte) + encoder.encode(range.toString()).length,
      inset: line - edge,
    };
  }
  return { byte: Number(block.dataset.byte), inset: top - edge };
}

/** Moves the scroller so `point`'s byte sits at its inset again. */
export function placeReading(root: HTMLElement, point: ReadingPoint) {
  const scroller = root.closest<HTMLElement>(SCROLLERS);
  const blocks = [...root.querySelectorAll<HTMLElement>("[data-byte]")];
  if (!scroller || !blocks.length) return;
  const after = blocks.findIndex((block) => Number(block.dataset.byte) > point.byte);
  const index = Math.max(0, (after < 0 ? blocks.length : after) - 1);
  const block = blocks[index];
  if (!block) return;
  const box = block.getBoundingClientRect();
  const from = Number(block.dataset.byte);
  const to = Number(blocks[index + 1]?.dataset.byte ?? from);
  const share = to > from ? Math.min(1, Math.max(0, (point.byte - from) / (to - from))) : 0;
  const y = box.top + share * box.height;
  scroller.scrollTop += y - scroller.getBoundingClientRect().top - point.inset;
}

function lastAbove(root: HTMLElement, y: number) {
  return [...root.querySelectorAll<HTMLElement>("[data-byte]")]
    .reverse()
    .find((block) => block.getBoundingClientRect().top <= y);
}
