import type { DiscussionResolution, NoteKind, PatchDiscussion } from "../../api/generated/changes";
import { providers } from "../../api/providers";

/** The words for a thread's resolution. */
export const RESOLUTION_LABELS = {
  open: "Open",
  resolved: "Resolved",
  comment: "Comment",
  unknown: "Discussion",
} as const satisfies Record<DiscussionResolution, string>;

/** The words for a note's kind where it names one; a draft names the Git hosting service. */
export function noteKindLabel(kind: Extract<NoteKind, "outdated" | "draft">) {
  return kind === "draft" ? `${providers().gitHosting.name} draft` : "Earlier revision";
}

/** Whether a thread shows its notes before the reader opens it. */
export function openByDefault(thread: PatchDiscussion) {
  return thread.resolution !== "resolved";
}
