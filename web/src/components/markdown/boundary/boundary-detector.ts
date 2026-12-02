/**
 * Stable-boundary detector for streaming Markdown: finds the completed blocks that will not
 * change as more text arrives. It covers code fences, blockquotes, lists and footnotes.
 */

import type { BlockContext } from "./block-context";
import {
  updateContext,
  isEmptyLine,
  isHeading,
  isThematicBreak,
  isBlockquoteStart,
  isListItemStart,
  isFootnoteDefinitionStart,
  isFootnoteContinuation,
  detectFenceStart,
  isSetextHeadingUnderline,
} from "./detector";

/** Returns the line a stable boundary falls on, or -1 when this check finds none. */
interface StabilityChecker {
  check(lineIndex: number, context: BlockContext, lines: string[]): number;
}

/** Ends a list at the first line after an empty one that neither continues nor indents it. */
class ListBoundaryChecker implements StabilityChecker {
  check(lineIndex: number, context: BlockContext, lines: string[]): number {
    if (!context.inList) {
      return -1;
    }

    // Until an empty line has been seen, the list has not ended.
    if (!context.listMayEnd) {
      return -1;
    }

    const line = lines[lineIndex] ?? "";
    const listItem = isListItemStart(line);
    const contentIndent = line.search(/\S/);
    const isListContent = contentIndent > (context.listIndent ?? 0);

    // The list ended at the empty line above when this line is no item, no list content
    // and not empty.
    if (!listItem && !isListContent && !isEmptyLine(line)) {
      return lineIndex - 1;
    }

    return -1;
  }
}

/** A new block that starts right under a non-empty line completes the block above. */
class NewBlockBoundaryChecker implements StabilityChecker {
  check(lineIndex: number, context: BlockContext, lines: string[]): number {
    const line = lines[lineIndex] ?? "";
    const prevLine = lines[lineIndex - 1] ?? "";

    if (isEmptyLine(prevLine)) {
      return -1;
    }

    if (isSetextHeadingUnderline(line, prevLine)) {
      return lineIndex - 1;
    }

    // Inside a list, a fence, heading or rule may be the item's own content.
    if (context.inList) {
      return -1;
    }

    if (isHeading(line)) {
      return lineIndex - 1;
    }

    if (detectFenceStart(line)) {
      return lineIndex - 1;
    }

    // A blockquote or a list that starts here, not one that continues.
    if (isBlockquoteStart(line) && !isBlockquoteStart(prevLine)) {
      return lineIndex - 1;
    }

    if (isListItemStart(line) && !isListItemStart(prevLine)) {
      return lineIndex - 1;
    }

    return -1;
  }
}

/** An empty line ends the paragraph above it, except inside a list. */
class EmptyLineBoundaryChecker implements StabilityChecker {
  check(lineIndex: number, context: BlockContext, lines: string[]): number {
    const line = lines[lineIndex] ?? "";
    const prevLine = lines[lineIndex - 1] ?? "";

    if (isEmptyLine(line) && !isEmptyLine(prevLine) && !context.inList) {
      return lineIndex;
    }

    return -1;
  }
}

export class BoundaryDetector {
  private readonly listBoundaryChecker = new ListBoundaryChecker();
  private readonly checkers: readonly StabilityChecker[] = [
    new NewBlockBoundaryChecker(),
    new EmptyLineBoundaryChecker(),
  ];

  /** Detect the last stable line of one input slice. */
  findStableBoundary(lines: string[], context: BlockContext): number {
    let stableLine = -1;
    let tempContext = context;
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i] ?? "";
      const wasInFencedCode = tempContext.inFencedCode;
      const wasInList = tempContext.inList;

      // ListContextUpdater clears `inList` while it consumes the first
      // unindented block after a blank line. Running the checker only after
      // that update made its list-end branch unreachable, so the completed
      // list and the following live block both stayed volatile. Detect the
      // boundary against the prior context, then clear the list before the
      // current line enters the updater chain. This also lets a heading or
      // fence after the list establish its own context instead of inheriting
      // stale list state through the higher-priority updater.
      const listBoundaryBeforeLine = this.listBoundaryChecker.check(i, tempContext, lines);
      if (listBoundaryBeforeLine >= 0) {
        tempContext = {
          ...tempContext,
          inList: false,
          listOrdered: undefined,
          listIndent: undefined,
          listMayEnd: false,
        };
      }
      // FootnoteContextUpdater has the same transition shape. An unindented
      // line ends the definition, but clearing the flag before the checker ran
      // hid the boundary and prevented the new line's own updater from running.
      const footnoteBoundaryBeforeLine =
        tempContext.inFootnote &&
        !isEmptyLine(line) &&
        !isFootnoteContinuation(line) &&
        !isFootnoteDefinitionStart(line)
          ? i - 1
          : -1;
      if (footnoteBoundaryBeforeLine >= 0) {
        tempContext = { ...tempContext, inFootnote: false };
      }

      // A fence, heading or thematic break completes the block above, even on the last
      // line, unless the line above is inside a code block or a list, where it may be
      // the item's own content. A Setext underline belongs to the heading above it.
      const prevLine = i > 0 ? lines[i - 1] : "";
      const isSetextUnderline = i > 0 && isSetextHeadingUnderline(line, prevLine);
      const hasExplicitBlockBoundary =
        detectFenceStart(line) || isHeading(line) || isThematicBreak(line);

      if (!wasInFencedCode && !wasInList && hasExplicitBlockBoundary && !isSetextUnderline) {
        stableLine = i - 1;
      }

      tempContext = updateContext(line, tempContext);

      if (listBoundaryBeforeLine >= 0) {
        stableLine = listBoundaryBeforeLine;
      }
      if (footnoteBoundaryBeforeLine >= 0) {
        stableLine = footnoteBoundaryBeforeLine;
      }

      if (wasInFencedCode && !tempContext.inFencedCode) {
        if (i < lines.length - 1) {
          stableLine = i;
        }
        continue;
      }

      if (tempContext.inFencedCode) {
        continue;
      }

      const stablePoint = this.checkStability(i, tempContext, lines);
      if (stablePoint >= 0) {
        stableLine = stablePoint;
      }
    }

    return stableLine;
  }

  /** The stable boundary line `lineIndex` reveals, or -1: the first checker that finds one. */
  private checkStability(lineIndex: number, context: BlockContext, lines: string[]): number {
    // The first line is never stable.
    if (lineIndex === 0) {
      return -1;
    }

    const line = lines[lineIndex] ?? "";
    const prevLine = lines[lineIndex - 1] ?? "";

    // Inside a footnote an empty line separates paragraphs. Only a definition followed
    // by an unindented line is complete; the footnote's indent must not read as code.
    if (context.inFootnote) {
      if (isFootnoteDefinitionStart(prevLine) && !isEmptyLine(line)) {
        if (isFootnoteContinuation(line)) {
          return -1;
        }
        return lineIndex - 1;
      }
      return -1;
    }

    // A heading or thematic break above is a complete block.
    if (isHeading(prevLine) || isThematicBreak(prevLine)) {
      return lineIndex - 1;
    }

    // So is a Setext heading whose underline is the line above.
    if (isSetextHeadingUnderline(prevLine, lines[lineIndex - 2])) {
      return lineIndex - 1;
    }

    // The last line is never stable: more text may follow.
    const isLastLine = lineIndex >= lines.length - 1;
    if (isLastLine) {
      return -1;
    }

    for (const checker of this.checkers) {
      const stablePoint = checker.check(lineIndex, context, lines);
      if (stablePoint >= 0) {
        return stablePoint;
      }
    }

    return -1;
  }
}
