import { useState } from "react";
import type { DocumentDisplay } from "../../../api/generated/reports";
import type { MessageHistoryItem } from "../../../api/generated/sessions";
import type { TranscriptItem, TranscriptPart } from "../../../api/generated/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { reasonLabel } from "../../../lib/presentation";
import { ExpandedOutput } from "./output/ExpandedOutput";
import { ToolHeading } from "./ToolHeading";
import { groupParts, openKey } from "./tool-activity";
import type { ToolCatalog } from "./tool-activity";
import { MarkdownContent } from "../../../components/markdown/MarkdownContent";
import type { ProvisionalReply } from "./timeline-rows";
import { inlineProseReference } from "./useInlineProse";
import type { InlineProse } from "./useInlineProse";
import type { FoundOutput } from "./find/destination";
import { QuestionRow } from "./questions/QuestionRow";
import type { Questions } from "./questions/useQuestions";

type Props = {
  readonly target: SessionAddress;
  readonly entry: TranscriptItem | undefined;
  readonly delivery: MessageHistoryItem | undefined;
  readonly preferReceipt: boolean;
  readonly provisional: ProvisionalReply | undefined;
  readonly knownTools: ToolCatalog;
  readonly generation: string;
  readonly reference: string | undefined;
  readonly onReference: (reference: string | undefined) => void;
  readonly onReadRange: (element: HTMLElement) => boolean;
  readonly expanded: ReadonlySet<string>;
  readonly prose: ReadonlyMap<string, InlineProse | null>;
  readonly toggle: (key: string, open: boolean) => void;
  readonly extra?: { readonly items: readonly TranscriptPart[]; readonly next: string | null };
  readonly onMoreParts: (cursor: string) => void;
  readonly found?: FoundOutput;
  readonly questions: Questions;
  readonly observeQuestion: (node: HTMLElement, key: string) => () => void;
};

export function ItemBody({
  entry,
  delivery,
  preferReceipt,
  provisional,
  knownTools,
  target,
  generation,
  reference,
  onReference,
  onReadRange,
  expanded,
  prose,
  toggle,
  extra,
  onMoreParts,
  found,
  questions,
  observeQuestion,
}: Props) {
  // Keep the first rendered body mounted when the other source catches up.
  const [receiptFirst] = useState(() => delivery !== undefined && (!entry || preferReceipt));
  const receiptText =
    !found && (!entry || (receiptFirst && preferReceipt)) ? delivery?.text : undefined;
  const quote = delivery?.attachment?.quote;
  const outcomeDetail = delivery?.outcomeDetail;
  const next = extra ? extra.next : entry?.partsCursor;
  const sourceParts = [...(entry?.parts ?? []), ...(extra?.items ?? [])];
  const parts = entry ? groupParts(entry, sourceParts, knownTools) : [];
  const wholeEntry =
    entry?.contentRef && !sourceParts.some((part) => part.contentRef === entry.contentRef)
      ? entry.contentRef
      : undefined;
  const entryFormat = parts.some((group) => group.kind === "prose") ? "markdown" : "text";
  const singlePart = sourceParts.length === 1 ? sourceParts[0] : undefined;
  const singleRef = entry && singlePart && inlineProseReference(entry, singlePart);
  const wholeIsInline = singleRef && !reference && prose.get(singleRef) != null;

  function disclosure(
    entryId: string,
    ref: string,
    format: "markdown" | "text",
    entire = false,
    match?: FoundOutput,
  ) {
    const open = reference === ref;
    return (
      <div className="stack">
        <button
          type="button"
          className="output-disclosure quiet-button"
          onClick={() => onReference(open ? undefined : ref)}
          aria-expanded={open}
        >
          {entire
            ? open
              ? "Close complete entry"
              : "Read complete entry"
            : open
              ? "Close full output"
              : "Read full output"}
        </button>
        {open && (
          <ExpandedOutput
            key={
              match
                ? ref + ":" + (match.destination.document?.byteStart ?? match.destination.offset)
                : ref
            }
            target={target}
            generation={generation}
            entryId={entryId}
            reference={ref}
            format={format}
            onReadRange={onReadRange}
            {...(match ? { found: match } : {})}
          />
        )}
      </div>
    );
  }

  function value(current: TranscriptItem, part: TranscriptPart, key: string) {
    if (part.kind === "user_question")
      return (
        <QuestionRow
          key={key}
          requestId={part.requestId}
          turnId={current.turnId}
          itemId={current.entryId}
          {...(part.status ? { recordedStatus: part.status } : {})}
          {...(part.answers ? { answers: part.answers } : {})}
          items={part.questions}
          questions={questions}
          observe={observeQuestion}
        />
      );
    if (found && found.destination.nativeIndex === (part.nativeIndex ?? null)) {
      const { contentRef, markdown, nativeIndex } = found.destination;
      return (
        <div className="stack" key={key}>
          {disclosure(
            current.entryId,
            contentRef,
            markdown ? "markdown" : "text",
            nativeIndex === null,
            found,
          )}
        </div>
      );
    }
    const formatted = part.kind !== "tool_call" && part.kind !== "tool_result";
    const inlineRef = inlineProseReference(current, part);
    const complete = inlineRef && !reference ? prose.get(inlineRef) : undefined;
    const sameReply = part === singlePart && part.kind === "assistant_text" && !next;
    return (
      <div className="stack" key={key}>
        {(!part.contentRef || reference !== part.contentRef) &&
          (formatted ? (
            <Prose
              key={sameReply ? current.turnId : undefined}
              complete={complete || undefined}
              display={"display" in part ? part.display : undefined}
              preview={part.text}
              waiting={Boolean(sameReply && inlineRef && !reference && complete === undefined)}
            />
          ) : part.text.trim() ? (
            <pre className="tool-output-line">{part.text}</pre>
          ) : null)}
        {part.contentRef &&
          complete == null &&
          disclosure(current.entryId, part.contentRef, formatted ? "markdown" : "text")}
      </div>
    );
  }

  const body = entry
    ? parts.map((group, index) => {
        if (group.kind === "prose") return value(entry, group.part, `part:${index}`);
        const key = openKey(entry.entryId, group.callId);
        const content = group.parts.filter(
          (part) =>
            part.contentRef ||
            /\S/u.test(part.text) ||
            (found && found.destination.nativeIndex === (part.nativeIndex ?? null)),
        );
        const heading = (
          <ToolHeading call={group.call} state={group.state} timestamp={entry.timestamp} />
        );
        if (!content.length)
          return (
            <div className="tool-summary" key={`${key}:${index}`}>
              {heading}
            </div>
          );
        const open = expanded.has(key);
        return (
          <details
            className="tool-disclosure"
            key={`${key}:${index}`}
            open={open}
            onToggle={(event) => toggle(key, event.currentTarget.open)}
          >
            <summary data-tool-call={group.callId}>{heading}</summary>
            {open && (
              <div className="tool-content stack">
                {content.map((item, ordinal) => value(entry, item, `tool:${ordinal}`))}
              </div>
            )}
          </details>
        );
      })
    : provisional
      ? [
          <div className="stack" key="part:0">
            <Prose key={provisional.turnId} preview={provisional.text} provisional />
          </div>,
        ]
      : [];
  return (
    <>
      {(receiptText || quote || outcomeDetail) && (
        <div className="timeline-delivery">
          {quote && (
            <blockquote>
              <MarkdownContent source={quote} />
            </blockquote>
          )}
          {receiptText && <MarkdownContent source={receiptText} />}
          {outcomeDetail && <small className="meta">{reasonLabel(outcomeDetail)}</small>}
        </div>
      )}
      {!receiptText && body}
      {entry &&
        wholeEntry &&
        !wholeIsInline &&
        !receiptText &&
        !found &&
        disclosure(entry.entryId, wholeEntry, entryFormat, true)}
      {next && !receiptText && (
        <button className="quiet-button" type="button" onClick={() => onMoreParts(next)}>
          More parts
        </button>
      )}
    </>
  );
}

function Prose({
  complete,
  display,
  preview,
  provisional = false,
  waiting = false,
}: {
  readonly complete?: InlineProse | undefined;
  readonly display?: DocumentDisplay | null | undefined;
  readonly preview: string;
  readonly provisional?: boolean;
  readonly waiting?: boolean;
}) {
  const [lastPreview, setLastPreview] = useState<string>();
  // Native pages can expose a clipped prefix before the same item's complete part arrives.
  const held = waiting && lastPreview?.startsWith(preview) ? lastPreview : undefined;
  const snapshot = provisional ? preview : held;
  if (lastPreview !== snapshot) setLastPreview(snapshot);

  return (
    <>
      {complete?.kind === "prepared" ? (
        <MarkdownContent tree={complete.tree} display={complete.display} />
      ) : (
        <MarkdownContent
          source={complete?.text ?? held ?? preview}
          display={complete?.display ?? display}
          provisional={provisional || held !== undefined}
          formattingLimit={complete?.kind === "formatting-limit"}
        />
      )}
      {held !== undefined && (
        <p className="meta" role="status">
          Live preview · Loading complete reply…
        </p>
      )}
    </>
  );
}
