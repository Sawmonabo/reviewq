import { useContext } from "react";
import type { PatchDiscussion, PatchDiscussionNote } from "../../../api/generated/changes";
import { DiscussionThread } from "../DiscussionThread";
import { openByDefault } from "../note-kinds";
import { threadExpansion } from "./useExpandedChangesThread";

export function ChangesThread({
  thread,
  outside = false,
  previewNote,
  onJump,
}: {
  readonly thread: PatchDiscussion;
  readonly outside?: boolean;
  readonly previewNote?: ((note: PatchDiscussionNote) => string | undefined) | undefined;
  readonly onJump?: (() => void) | undefined;
}) {
  const expansion = useContext(threadExpansion);
  const target =
    expansion?.target?.thread.discussionId === thread.discussionId ? expansion.target : undefined;
  const expanded = expansion?.state.get(thread.discussionId) ?? openByDefault(thread);
  return (
    <DiscussionThread
      thread={thread}
      outside={outside}
      previewNote={previewNote}
      presentation="changes"
      onJump={onJump}
      expanded={expanded}
      selectedNote={target?.noteId}
      draft={target?.kind === "draft"}
      onExpanded={(open) => {
        if (expanded !== open) expansion?.update(thread.discussionId, open);
      }}
    />
  );
}
