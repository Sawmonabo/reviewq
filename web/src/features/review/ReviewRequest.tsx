import type { RunDetail } from "../../api/generated/sessions";
import { transcriptContent, transcriptDocument, transcriptPage } from "../../api/transcripts";
import type { SessionAddress } from "../../api/transcripts";
import { MarkdownContent } from "../../components/markdown/MarkdownContent";
import { MarkdownDocument } from "../../components/markdown/document/MarkdownDocument";
import { Notice } from "../../components/Notice";
import { useResource } from "../../hooks/useResource";
import { documentSource } from "./transcript/output/document";

type Input = NonNullable<NonNullable<RunDetail["requestEvidence"]>["input"]>;
// The request whole, or past one reply's cap its record's reference with its first page.
type Request =
  | string
  | {
      readonly reference: string;
      readonly sha256: string;
      readonly byteLength: number;
      readonly start: string;
    };

export function ReviewRequest({
  target,
  input,
}: {
  readonly target: SessionAddress;
  readonly input: Input;
}) {
  const request = useResource(
    JSON.stringify(["review-input", target.runId, target.sessionKey, input]),
    (signal) => readInput(target, input, signal),
  );
  if (!request.data && !request.error) return null;
  return (
    <section className="review-request">
      <h3>{input.slot === "review_request" ? "Review request" : "Skill arguments"}</h3>
      {request.error && <Notice retry={request.retry}>{request.error}</Notice>}
      {request.data &&
        (typeof request.data === "string" ? (
          <MarkdownContent source={request.data} />
        ) : (
          // Past one reply's cap: the request in windows the service cuts from the record.
          <MarkdownDocument
            source={{
              kind: "transcript",
              key: `${target.runId}:${target.sessionKey}:${request.data.reference}:${request.data.sha256}`,
              target,
              ref: request.data.reference,
              sha256: request.data.sha256,
              byteLength: request.data.byteLength,
            }}
            sourceClassName="prose-source"
          >
            <MarkdownContent source={request.data.start} formattingLimit />
          </MarkdownDocument>
        ))}
    </section>
  );
}

async function readInput(
  target: SessionAddress,
  input: Input,
  signal: AbortSignal,
): Promise<{ data: Request; cursor: string }> {
  const { data, cursor } = await transcriptPage(
    target,
    { aroundId: input.entryId, limit: 1 },
    signal,
  );
  const entry = data.items.find(
    (item) => item.entryId === input.entryId && item.turnId === input.turnId,
  );
  if (
    data.reset ||
    data.generation !== input.generation ||
    !entry ||
    entry.partsCursor ||
    !entry.parts.length ||
    !entry.parts.every((part) => part.kind === "user_prompt")
  ) {
    throw new Error("The original review request could not be verified.");
  }
  const reference =
    entry.contentRef ?? (entry.parts.length === 1 ? entry.parts[0]?.contentRef : undefined);
  if (!reference) {
    const text = entry.parts.map((part) => part.text).join("\n");
    if (
      entry.parts.some((part) => part.contentRef) ||
      new TextEncoder().encode(text).length !== entry.textBytes
    )
      throw new Error("The original review request is incomplete.");
    return { data: text, cursor };
  }
  const content = await transcriptContent(
    target,
    entry.entryId,
    data.generation,
    reference,
    undefined,
    signal,
  );
  if (content.offset !== 0) throw new Error("The original review request is incomplete.");
  if (content.complete && !content.nextCursor) return { data: content.text, cursor };
  const { data: page } = await transcriptDocument(
    target,
    entry.entryId,
    data.generation,
    reference,
    { byteOffset: 0 },
    signal,
  );
  return {
    data: {
      reference,
      sha256: page.sha256,
      byteLength: page.byteLength,
      start: documentSource(page),
    },
    cursor,
  };
}
