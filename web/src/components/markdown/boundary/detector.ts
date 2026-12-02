/**
 * Block-type detection and the context a line leaves open.
 */

import type { BlockContext } from "./block-context";

/** Updates the context after one line, or returns null to let the next updater try. */
interface ContextUpdater {
  update(line: string, context: BlockContext): BlockContext | null;
}

const RE_FENCE_START = /^(\s*)((`{3,})|(~{3,}))/;
const RE_FENCE_END = /^\s{0,3}(`{3,}|~{3,})\s*$/;
const RE_EMPTY_LINE = /^\s*$/;
const RE_HEADING = /^#{1,6}\s/;
const RE_THEMATIC_BREAK = /^\s*(\*{3,}|-{3,}|_{3,})\s*$/;
const RE_SETEXT_UNDERLINE = /^\s*(?:={3,}|-{3,})\s*$/;
const RE_BLOCKQUOTE = /^\s{0,3}>/;
const RE_FOOTNOTE_DEFINITION = /^\[\^([^\]]+)\]:\s/;
const RE_FOOTNOTE_CONTINUATION = /^(?: {4}|\t)/;

export function detectFenceStart(line: string): { char: string; length: number } | null {
  const match = line.match(RE_FENCE_START);
  const fence = match?.[2];
  if (fence) {
    return { char: fence.charAt(0), length: fence.length };
  }
  return null;
}

function detectFenceEnd(line: string, context: BlockContext): boolean {
  if (!context.inFencedCode || !context.fenceChar || !context.fenceLength) {
    return false;
  }

  const fence = line.match(RE_FENCE_END)?.[1];
  return (
    fence !== undefined &&
    fence.startsWith(context.fenceChar) &&
    fence.length >= context.fenceLength
  );
}

export function isEmptyLine(line: string): boolean {
  return RE_EMPTY_LINE.test(line);
}

/** Whether `line` underlines `prevLine` as a Setext heading (`===` or `---`). */
export function isSetextHeadingUnderline(line: string, prevLine?: string): boolean {
  // Test the anchored shape before trimming either line. On an ordinary
  // growing paragraph this rejects at its first non-space code unit instead
  // of copying and scanning the entire volatile line on every reveal.
  if (!RE_SETEXT_UNDERLINE.test(line)) {
    return false;
  }

  if (!prevLine) {
    return false;
  }

  const trimmedPrev = prevLine.trim();

  if (trimmedPrev === "") {
    return false;
  }

  // An ATX heading or a thematic break above is not underlined.
  if (/^#{1,6}\s/.test(trimmedPrev) || /^(\*{3,}|-{3,}|_{3,})\s*$/.test(trimmedPrev)) {
    return false;
  }

  // Nor is a list item, a blockquote or a code fence.
  if (/^(\s*)([-*+])\s/.test(trimmedPrev) || /^(\s*)(\d{1,9})[.)]\s/.test(trimmedPrev)) {
    return false;
  }

  if (/^\s{0,3}>/.test(trimmedPrev)) {
    return false;
  }

  if (/^(\s*)(`{3,}|~{3,})/.test(trimmedPrev)) {
    return false;
  }

  // Both the underline and the text it underlines are indented by at most three spaces.
  const underlineIndent = line.match(/^(\s*)/)?.[1]?.length ?? 0;
  if (underlineIndent > 3) {
    return false;
  }

  const contentIndent = prevLine.match(/^(\s*)/)?.[1]?.length ?? 0;
  if (contentIndent > 3) {
    return false;
  }

  return true;
}

export function isHeading(line: string): boolean {
  return RE_HEADING.test(line);
}

export function isThematicBreak(line: string): boolean {
  return RE_THEMATIC_BREAK.test(line);
}

/**
 * Whether `line` opens a list item: a bullet or an ordered marker followed by whitespace,
 * at any indent. An indented item continues the list item above it.
 */
export function isListItemStart(line: string): { ordered: boolean; indent: number } | null {
  const match = line.match(/^(\s*)([-*+]|\d{1,9}[.)])(.*)/);
  if (match) {
    const indent = match[1]?.length ?? 0;
    const marker = match[2] ?? "";
    const rest = match[3] ?? "";

    // CommonMark requires whitespace after a bullet/ordered marker for it
    // to open a list item. Without this guard, a paragraph that merely
    // STARTS with a marker char and no space — `**bold**`, `*emphasis*`,
    // `-dash`, `1.5x` — is misread as a list item. That is not just a
    // cosmetic slip: it opens a phantom list whose `listMayEnd` state
    // treats every following blank-line-separated paragraph as another
    // loose-list item, so `findStableBoundary` never commits a boundary.
    // The streaming committed prefix then stays empty for the whole
    // message (assistant prose leads almost every section with `**…**`),
    // which both defeats the "streaming disabled = reveal per committed
    // block" path AND forces the volatile tail to re-parse the entire
    // message every tick. `rest` starting with whitespace covers both "- text"
    // and the indented "    -   " empty/continuation item; an empty
    // `rest` (marker at EOL) stays a non-list, matching prior behaviour.
    if (/^\s/.test(rest)) {
      const isOrdered = /^\d{1,9}[.)]/.test(marker);
      return { ordered: isOrdered, indent };
    }
  }

  return null;
}

export function isBlockquoteStart(line: string): boolean {
  return RE_BLOCKQUOTE.test(line);
}

/** Whether `line` starts a footnote definition, such as `[^1]: text`. */
export function isFootnoteDefinitionStart(line: string): boolean {
  return RE_FOOTNOTE_DEFINITION.test(line);
}

/** Whether `line` continues a footnote definition: it starts with four spaces or a tab. */
export function isFootnoteContinuation(line: string): boolean {
  return RE_FOOTNOTE_CONTINUATION.test(line);
}

/** Opens and closes fenced code blocks. Runs first: inside one, no other block starts. */
class CodeContextUpdater implements ContextUpdater {
  update(line: string, context: BlockContext): BlockContext | null {
    if (context.inFencedCode) {
      if (detectFenceEnd(line, context)) {
        return {
          ...context,
          inFencedCode: false,
          fenceChar: undefined,
          fenceLength: undefined,
        };
      }
      return null;
    }

    const fence = detectFenceStart(line);
    if (fence) {
      return {
        ...context,
        inFencedCode: true,
        fenceChar: fence.char,
        fenceLength: fence.length,
      };
    }

    return null;
  }
}

/**
 * Opens footnote definitions and keeps them open. The caller ends a footnote before this
 * runs when the line is neither empty, indented nor another definition, so inside a
 * footnote this sees only those three kinds of line.
 */
class FootnoteContextUpdater implements ContextUpdater {
  update(line: string, context: BlockContext): BlockContext | null {
    if (!context.inFootnote && isFootnoteDefinitionStart(line)) {
      return { ...context, inFootnote: true };
    }

    if (context.inFootnote) {
      // Another definition replaces this one; an empty line separates paragraphs inside it.
      if (isFootnoteDefinitionStart(line) || isEmptyLine(line)) {
        return context;
      }

      // An indented fence inside an open code block, or a tab-indented quote, ends it.
      if (detectFenceStart(line) || isBlockquoteStart(line)) {
        return { ...context, inFootnote: false };
      }

      // Every other line here is indented, so it continues the footnote.
      return context;
    }

    return null;
  }
}

class ListContextUpdater implements ContextUpdater {
  update(line: string, context: BlockContext): BlockContext | null {
    const listItem = isListItemStart(line);

    if (context.inList) {
      if (context.listMayEnd) {
        // The line above was empty: this line either continues the list or ends it.
        if (listItem) {
          // An item of the same kind and level continues the list; any other starts a new one.
          if (listItem.ordered === context.listOrdered && listItem.indent === context.listIndent) {
            return { ...context, listMayEnd: false };
          }
          return {
            ...context,
            listOrdered: listItem.ordered,
            listIndent: listItem.indent,
            listMayEnd: false,
          };
        } else if (this.isListContinuation(line, context.listIndent ?? 0)) {
          const listMayEnd = isEmptyLine(line);
          return listMayEnd === context.listMayEnd ? context : { ...context, listMayEnd };
        } else {
          return {
            ...context,
            inList: false,
            listOrdered: undefined,
            listIndent: undefined,
            listMayEnd: false,
          };
        }
      } else {
        if (listItem) {
          return null;
        } else if (isEmptyLine(line)) {
          // An empty line may end the list; the next line decides.
          return { ...context, listMayEnd: true };
        } else if (this.isListContinuation(line, context.listIndent ?? 0)) {
          return null;
        } else {
          return {
            ...context,
            inList: false,
            listOrdered: undefined,
            listIndent: undefined,
            listMayEnd: false,
          };
        }
      }
    } else {
      if (listItem) {
        return {
          ...context,
          inList: true,
          listOrdered: listItem.ordered,
          listIndent: listItem.indent,
          listMayEnd: false,
        };
      }
    }

    return null;
  }

  /** An empty line, or one indented past the list marker, continues the list item. */
  private isListContinuation(line: string, listIndent: number): boolean {
    if (isEmptyLine(line)) {
      return true;
    }

    const contentIndent = line.search(/\S/);
    return contentIndent > listIndent;
  }
}

const updaters: readonly ContextUpdater[] = [
  new CodeContextUpdater(),
  new FootnoteContextUpdater(),
  new ListContextUpdater(),
];

export function createInitialContext(): BlockContext {
  return {
    inFencedCode: false,
    inList: false,
    inFootnote: false,
  };
}

/** The context after `line`: the first updater that handles the line decides it. */
export function updateContext(line: string, context: BlockContext): BlockContext {
  for (const updater of updaters) {
    const result = updater.update(line, context);
    if (result !== null) {
      return result;
    }
  }

  return context;
}
