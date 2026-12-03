import type { DiscussionResolution, NoteKind, PatchDiscussion } from "../../api/generated/changes";

/** The words for a thread's resolution. */
export const RESOLUTION_LABELS = {
  open: "Open",
  resolved: "Resolved",
  comment: "Comment",
  unknown: "Discussion",
} as const satisfies Record<DiscussionResolution, string>;

/** The words for a note's kind where it names one. */
export const NOTE_KIND_LABELS = {
  outdated: "Earlier revision",
  draft: "GitLab draft",
} as const satisfies Partial<Record<NoteKind, string>>;

/** Whether a thread shows its notes before the reader opens it. */
export function openByDefault(thread: PatchDiscussion) {
  return thread.resolution !== "resolved";
}
