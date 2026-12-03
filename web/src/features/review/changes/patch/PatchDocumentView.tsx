import { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import type { PatchDiscussion, PatchFile } from "../../../../api/generated/changes";
import { ChangesThread } from "../ChangesThread";
import { discussionPreview } from "../discussion-preview";
import { useExpandedChangesThread } from "../useExpandedChangesThread";
import { mountPatchDocument } from "./document";
import type { PatchDocument } from "./document";
import { threadLine } from "./position";
import { PATCH_RICH } from "./readiness";
import type { PatchRow } from "./rows";
import { createThreadViewport } from "./thread-viewport";

type Props = {
  readonly file: PatchFile;
  readonly text: string;
  readonly discussions: readonly PatchDiscussion[];
  readonly fragments?: readonly PatchRow[] | undefined;
};

/** Where a thread is drawn: not decided yet, below the patch, or inside the patch at its line. */
type ThreadSlot =
  | { readonly kind: "waiting" }
  | { readonly kind: "outside" }
  | { readonly kind: "inline"; readonly element: HTMLElement };

const WAITING: ThreadSlot = { kind: "waiting" };
const OUTSIDE: ThreadSlot = { kind: "outside" };

export function PatchDocumentView({ file, text, discussions, fragments }: Props) {
  const { oldPath, newPath, created, deleted } = file;
  const [patch, setPatch] = useState<PatchDocument>();
  const [observe] = useState(createThreadViewport);
  const mount = useCallback(
    (host: HTMLDivElement | null) => {
      if (!host) return;
      const rendered = mountPatchDocument(
        host,
        text,
        { oldPath, newPath, created, deleted },
        fragments,
      );
      setPatch(rendered);
      return rendered.release;
    },
    [oldPath, newPath, created, deleted, text, fragments],
  );
  const anchored =
    fragments && patch
      ? discussions.filter((thread) => {
          const line = threadLine(thread);
          return line && patch.hasAnchor(line.side, line.number);
        })
      : discussions;
  return (
    <>
      {patch &&
        anchored.map((thread) => (
          <ThreadPortal key={thread.discussionId} patch={patch} thread={thread} observe={observe} />
        ))}
      <div
        ref={mount}
        className={`patch-source ${PATCH_RICH}`}
        data-patch-etag={file.patchETag}
        tabIndex={fragments ? undefined : 0}
        aria-label={fragments ? undefined : "Selectable unified patch"}
        onCopy={(event) => {
          const selection = getSelection();
          if (!selection?.rangeCount || selection.isCollapsed) return;
          const range = selection.getRangeAt(0);
          const text = patch?.copy(range);
          if (text === undefined) return;
          event.clipboardData.setData("text/plain", text);
          event.preventDefault();
        }}
      />
    </>
  );
}

function ThreadPortal({
  patch,
  thread,
  observe,
}: {
  readonly patch: PatchDocument;
  readonly thread: PatchDiscussion;
  readonly observe: ReturnType<typeof createThreadViewport>;
}) {
  const [slot, setSlot] = useState<ThreadSlot>(WAITING);
  const [near, setNear] = useState(false);
  const expanded = useExpandedChangesThread(thread.discussionId);
  const inline = slot.kind === "inline" ? slot.element : undefined;
  useEffect(() => {
    if (inline) return observe(inline, setNear);
  }, [observe, inline]);
  const position = threadLine(thread);
  const side = position?.side;
  const line = position?.number;
  const attach = useCallback(
    (marker: HTMLSpanElement | null) => {
      if (!marker) return;
      const element =
        side !== undefined && line !== undefined ? patch.anchor(side, line) : undefined;
      setSlot((current) =>
        element
          ? current.kind === "inline" && current.element === element
            ? current
            : { kind: "inline", element }
          : OUTSIDE,
      );
    },
    [patch, side, line],
  );
  return (
    <>
      <span ref={attach} hidden />
      {inline &&
        createPortal(
          <ChangesThread
            thread={thread}
            previewNote={near || expanded ? undefined : discussionPreview}
          />,
          inline,
        )}
      {slot.kind === "outside" && <ChangesThread thread={thread} outside />}
    </>
  );
}
