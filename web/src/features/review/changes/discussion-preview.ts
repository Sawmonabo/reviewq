import { patchDiscussionText } from "../../../api/changes";
import type { PatchDiscussionNote } from "../../../api/generated/changes";
import { admitMarkdown, projectMarkdownText } from "../../../components/markdown/parse-markdown";

// Past the page's limits a preview projects the note's first 64 KiB, cut at a line's end.
const PREVIEW_PREFIX = 65_536;
const previews = new WeakMap<PatchDiscussionNote, string>();

export function discussionPreview(note: PatchDiscussionNote): string {
  const retained = patchDiscussionText(note) ?? previews.get(note);
  if (retained !== undefined) return retained;
  const text = projectMarkdownText(admitMarkdown(note.body) ? note.body : prefix(note.body));
  previews.set(note, text);
  return text;
}

function prefix(body: string) {
  const head = body.slice(0, PREVIEW_PREFIX);
  const line = head.lastIndexOf("\n");
  return line > 0 ? head.slice(0, line) : head;
}
