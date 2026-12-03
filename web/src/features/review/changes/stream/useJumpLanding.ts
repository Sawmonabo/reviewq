import { useLayoutEffect } from "react";
import type { RefObject } from "react";
import type { VirtualItem } from "@tanstack/react-virtual";
import type {
  DiscussionDestination,
  PatchFile,
  PatchSearchMatch,
} from "../../../../api/generated/changes";
import { highlightNote, noteMatch } from "../note-highlight";
import { setPatchMatch } from "../patch/decoration";
import { patchLineTarget, patchMatchRanges, sourceRanges, sourceRect } from "../patch/position";
import type { PatchLine, SourcePosition } from "../patch/position";
import { PATCH_PREPARED, patchSettled, SOURCE_SEEK } from "../patch/readiness";
import type { PatchScroll } from "../patch/usePatchScroll";
import { readingTop } from "../reading-top";

/** A requested file, and the line, source byte, code match or note to show in it. */
export type Jump = {
  readonly index: number;
  readonly inset: number;
  readonly focus: boolean;
  readonly line?: PatchLine | undefined;
  readonly source?: SourcePosition | undefined;
  readonly match?: CodeTarget | undefined;
  readonly note?: DiscussionDestination | undefined;
};

/** A code search match and the text it must still show. */
export type CodeTarget = { readonly match: PatchSearchMatch; readonly query: string };

/** The file navigation's moves that end a jump. */
type Landing = {
  readonly failed: (message: string) => void;
  readonly dropped: () => void;
  readonly landed: (index: number, offset: number) => void;
};

/**
 * Scrolls the requested file into place once its patch is drawn and measured, then marks the
 * match or note and focuses what the jump asks for.
 */
export function useJumpLanding({
  jump,
  host,
  scroller,
  files,
  wanted,
  virtual,
  generation,
  toolbar,
  toolbarHeight,
  patchScroll,
  noteTarget,
  onNoteFallback,
  navigate,
}: {
  readonly jump: Jump | undefined;
  readonly host: HTMLDivElement | null;
  readonly scroller: HTMLElement | null;
  readonly files: ReadonlyMap<number, PatchFile>;
  readonly wanted: ReadonlySet<number>;
  readonly virtual: readonly VirtualItem[];
  readonly generation: RefObject<number>;
  readonly toolbar: RefObject<HTMLDivElement | null>;
  readonly toolbarHeight: number;
  readonly patchScroll: PatchScroll;
  readonly noteTarget: DiscussionDestination | undefined;
  readonly onNoteFallback: (target: DiscussionDestination) => void;
  readonly navigate: Landing;
}) {
  useLayoutEffect(() => {
    if (!jump || !host || !scroller || !files.has(jump.index)) return;
    const scroll = scroller;
    if (files.get(jump.index)?.availability === "complete" && !wanted.has(jump.index)) {
      navigate.failed("Clear the current selection to open another patch.");
      return;
    }
    const file = host.querySelector<HTMLElement>(`[data-file-position="${jump.index + 1}"]`);
    if (!file) return;
    const requested = generation.current;
    let frame = 0;
    const observer = new ResizeObserver(schedule);
    const mutations = new MutationObserver(schedule);
    observer.observe(file);
    mutations.observe(file, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: [PATCH_PREPARED, SOURCE_SEEK],
    });
    schedule();
    return () => {
      cancelAnimationFrame(frame);
      mutations.disconnect();
      observer.disconnect();
    };

    function schedule() {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        if (requested !== generation.current || !file?.isConnected) return;
        if (!patchSettled(file)) return;
        // A newly pinned file can paint beyond its estimated slot before ResizeObserver
        // commits the real size. Scrolling there early can push the sticky header out of its parent.
        const slot = file.parentElement;
        const placement = virtual.find((item) => item.index === jump?.index);
        if (slot && placement && Math.abs(slot.offsetHeight - placement.size) > 1) return;
        const line = jump?.line && patchLineTarget(file, jump.line);
        const note = jump?.note;
        if (note && note !== noteTarget) {
          navigate.dropped();
          return;
        }
        const match = note && noteMatch(file, note);
        if (note && match?.kind !== "found") {
          if (!line && match?.kind === "not_drawn") {
            onNoteFallback(note);
            navigate.dropped();
          } else if (match?.kind === "gone")
            navigate.failed("This note occurrence is no longer available.");
          return;
        }
        const foundNote = match?.kind === "found" ? match : undefined;
        const row = line?.element;
        const source = jump?.source && sourceRect(file, jump.source);
        const code = jump?.match;
        const ranges = code
          ? patchMatchRanges(file, {
              line: { side: code.match.side, number: code.match.line },
              hunk: code.match.hunk,
              start: code.match.sourceStart,
              end: code.match.sourceEnd,
            })
          : [];
        if (!ranges.length && code && jump.source)
          ranges.push(...sourceRanges(file, jump.source, code.match.sourceEnd));
        const confirmedMatch =
          code && ranges.map((range) => range.toString()).join("") === code.query;
        const target =
          (foundNote && foundNote.range.getClientRects()[0]) ||
          (confirmedMatch && ranges[0]?.getClientRects()[0]) ||
          source ||
          line?.rect;
        if ((code && !confirmedMatch) || (!target && jump?.focus && (jump.line || jump.source))) {
          navigate.failed(
            code
              ? "The match is outside the available patch."
              : "This line is outside the available patch.",
          );
          return;
        }
        const viewTop = scroll.getBoundingClientRect().top;
        const top = () => readingTop(viewTop, toolbar.current);
        const inset = target
          ? -(jump?.focus ? 5 : (jump?.source?.inset ?? jump?.line?.inset ?? 0))
          : Math.min(jump?.inset ?? 0, Math.max(0, file.offsetHeight - 30));
        const before = scroll.scrollTop;
        const destination = (target?.top ?? file.getBoundingClientRect().top) + inset;
        patchScroll.move(scroll.scrollTop + destination - top());
        // The header can move from its natural position to sticky during landing.
        const residual = destination - (scroll.scrollTop - before) - top();
        if (Math.abs(residual) > 0.5) patchScroll.move(scroll.scrollTop + residual);
        // A distant seek changes which neighboring files the virtualizer measures.
        // Confirm the glyph against the updated viewport before handing keyboard focus to it.
        if (target && jump?.focus && Math.abs(scroll.scrollTop - before) > 1) {
          schedule();
          return;
        }
        setPatchMatch(confirmedMatch ? ranges : []);
        if (foundNote) highlightNote(foundNote.range);
        if (jump?.focus) {
          const focus =
            (foundNote && foundNote.article) ||
            row ||
            (confirmedMatch &&
              file.querySelector<HTMLElement>(".patch-source-window, pre[data-patch-etag]")) ||
            file.querySelector<HTMLElement>(".patch-file-title");
          if (focus) {
            focus.tabIndex = -1;
            focus.focus({ preventScroll: true });
          }
        }
        navigate.landed(jump!.index, scroll.scrollTop);
      });
    }
  }, [
    files,
    generation,
    host,
    jump,
    navigate,
    noteTarget,
    onNoteFallback,
    patchScroll,
    scroller,
    toolbar,
    toolbarHeight,
    virtual,
    wanted,
  ]);
}
