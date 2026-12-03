import { useState } from "react";
import { Icon } from "../../components/Icon";
import { MarkdownContent } from "../../components/markdown/MarkdownContent";
import type { PatchDiscussion, PatchDiscussionNote } from "../../api/generated/changes";
import { providers } from "../../api/providers";
import { initials } from "../../lib/initials";
import { formatActivityTime, safeUrl } from "../../lib/presentation";
import { RESOLUTION_LABELS, noteKindLabel, openByDefault } from "./note-kinds";
import "./discussion-thread.css";

/** A thread on its own, or a thread drawn in the Changes tab, which alone passes the rest. */
type Props =
  | { readonly thread: PatchDiscussion; readonly presentation?: undefined }
  | {
      readonly thread: PatchDiscussion;
      readonly presentation: "changes";
      readonly outside?: boolean;
      readonly expanded?: boolean | undefined;
      readonly onExpanded?: (open: boolean) => void;
      readonly previewNote?: ((note: PatchDiscussionNote) => string | undefined) | undefined;
      readonly onJump?: (() => void) | undefined;
      readonly selectedNote?: string | undefined;
      readonly draft?: boolean | undefined;
    };

const CONFIGURED_REVIEWER = "Configured reviewer";

export function DiscussionThread(props: Props) {
  const { thread, presentation } = props;
  const inChanges = props.presentation === "changes" ? props : undefined;
  const outside = inChanges?.outside ?? false;
  const onJump = inChanges?.onJump;
  const [localOpen, setLocalOpen] = useState(() => openByDefault(thread));
  const open = inChanges?.expanded ?? localOpen;
  const first = thread.notes[0];
  const source = safeUrl(thread.webUrl);
  const changes = Boolean(inChanges);
  const anchor = thread.anchor;
  const endpoint = changes ? (anchor?.range?.end ?? anchor) : anchor;
  const line = endpoint?.newLine ?? endpoint?.oldLine;
  const lineSide = endpoint?.newLine == null ? "old" : "new";
  const path = lineSide === "old" ? anchor?.oldPath : anchor?.newPath;
  const head = anchor?.headSha;
  if (!first) return null;
  const status = inChanges?.draft ? noteKindLabel("draft") : RESOLUTION_LABELS[thread.resolution];
  const subject =
    first.body
      .replace(/<!--[\s\S]*?-->|<[^>]+>/g, "")
      .split("\n")
      .map((line) => line.trim())
      .find(Boolean)
      ?.replace(/^#{1,6}\s+|\*\*|__|[_*`](?=\S)|(?<=\S)[_*`]/g, "")
      .slice(0, 150) || "Discussion";
  return (
    <details
      className="patch-discussion"
      data-discussion-id={thread.discussionId}
      data-presentation={presentation}
      data-resolution={thread.resolution}
      open={open}
      onToggle={(event) => {
        const next = event.currentTarget.open;
        if (inChanges?.onExpanded) inChanges.onExpanded(next);
        else setLocalOpen(next);
      }}
    >
      <summary>
        <span className="discussion-heading">
          <span
            className={changes ? "discussion-status" : "row-tag"}
            data-review-kind={threadTagKind(thread)}
          >
            {status}
          </span>
          <strong className="discussion-subject truncate">{subject}</strong>
          {(changes || !open) && thread.outdated && <small>{noteKindLabel("outdated")}</small>}
          {!open && !thread.outdated && outside && <small>Outside the displayed diff</small>}
          {thread.notes.length > 1 && <small>{thread.notes.length} comments</small>}
        </span>
      </summary>
      {open && (
        <>
          {(path || thread.outdated || outside) && (
            <div className="discussion-location">
              {changes ? (
                <>
                  {path && <code>{path}</code>}
                  {endpoint?.oldLine != null && (
                    <span className="discussion-line">Old {endpoint.oldLine}</span>
                  )}
                  {endpoint?.newLine != null && (
                    <span className="discussion-line">New {endpoint.newLine}</span>
                  )}
                  {thread.outdated && typeof head === "string" && (
                    <span title={head}>
                      Source <code>{head.slice(0, 12)}</code>
                    </span>
                  )}
                  {!thread.outdated && outside && <span>Outside the displayed diff</span>}
                  {onJump && (
                    <button type="button" className="discussion-jump" onClick={onJump}>
                      Jump to line
                    </button>
                  )}
                </>
              ) : (
                <>
                  <strong>{thread.outdated ? noteKindLabel("outdated") : "Code discussion"}</strong>
                  {path && (
                    <code>
                      {path}
                      {line != null ? `:${lineSide} ${line}` : ""}
                    </code>
                  )}
                  {thread.outdated && typeof head === "string" && (
                    <span title={head}>Commented on {head.slice(0, 12)}</span>
                  )}
                </>
              )}
            </div>
          )}
          {thread.notes.map((note) => {
            const selected = note.noteId === inChanges?.selectedNote;
            const preview = selected ? undefined : inChanges?.previewNote?.(note);
            const href = safeUrl(note.webUrl);
            const openNote = `Open note in ${providers().gitHosting.name}`;
            const stamp = note.createdAt ? (
              <time dateTime={note.createdAt}>{formatActivityTime(note.createdAt)}</time>
            ) : (
              openNote
            );
            return (
              <article
                className="discussion-note stack"
                data-discussion-note={changes ? note.noteId : undefined}
                data-discussion-source={preview !== undefined ? note.noteId : undefined}
                data-selected-note={selected ? note.noteId : undefined}
                tabIndex={selected ? -1 : undefined}
                key={note.noteId}
              >
                <header className="discussion-note-meta">
                  <span className="avatar" aria-hidden="true">
                    {changes
                      ? initials(note.author, "first-and-last")
                      : initials(note.author, "first-two-units")}
                  </span>
                  <strong title={note.author}>{note.author}</strong>
                  {note.ours && <span className="meta">{CONFIGURED_REVIEWER}</span>}
                  {href ? (
                    <a
                      className={changes && !note.createdAt ? "discussion-note-link" : "meta"}
                      target="_blank"
                      rel="noreferrer"
                      href={href}
                      aria-label={changes && !note.createdAt ? openNote : undefined}
                      title={openNote}
                    >
                      {changes && !note.createdAt ? (
                        <Icon name="external" size={11} />
                      ) : (
                        <>{stamp} ↗</>
                      )}
                    </a>
                  ) : (
                    note.createdAt && <span className="meta">{stamp}</span>
                  )}
                </header>
                {preview === undefined ? (
                  <MarkdownContent source={note.body} base={source} />
                ) : (
                  <div className="discussion-note-preview">{preview}</div>
                )}
              </article>
            );
          })}
        </>
      )}
    </details>
  );
}

/** The queue tag kind a thread's status pill borrows its colour from. */
function threadTagKind(thread: PatchDiscussion) {
  return thread.resolution === "open"
    ? "thread_reply"
    : thread.resolution === "resolved"
      ? "reviewed"
      : undefined;
}
