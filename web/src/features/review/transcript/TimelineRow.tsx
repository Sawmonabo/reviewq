import type { VirtualItem } from "@tanstack/react-virtual";
import type { ComponentProps } from "react";
import type { HostProviderDto } from "../../../api/generated/sessions";
import { ItemBody } from "./ItemBody";
import { ItemHeading } from "./ItemHeading";
import { messageAuthor } from "./message-author";
import { historyId } from "./timeline-rows";
import type { VisibleRow } from "./timeline-rows";
import { FileReadPack } from "./FileReadPack";
import { ToolRunHeader } from "./ToolActivity";
import { toolOnly } from "./tool-activity";
import type { ReadTarget, ToolRun } from "./tool-activity";

type BodyProps = ComponentProps<typeof ItemBody>;
type Props = Omit<
  BodyProps,
  "entry" | "delivery" | "provisional" | "generation" | "onMoreParts" | "onReference"
> & {
  readonly item: VirtualItem;
  readonly row: VisibleRow;
  readonly previous: VisibleRow | undefined;
  readonly measure: (node: Element | null) => void;
  readonly child: boolean;
  readonly provider: HostProviderDto;
  readonly generation: string | undefined;
  readonly onExpandRun: (run: ToolRun) => void;
  readonly onInspect: (at: ReadTarget) => void;
  readonly onMoreParts: (itemId: string, rowId: string, cursor: string) => void;
  readonly onReference: (rowId: string, reference: string | undefined) => void;
};

/** One virtual row of the conversation: a tool group or one message with its heading and body. */
export function TimelineRow({
  item,
  row,
  previous,
  measure,
  child,
  provider,
  generation,
  onExpandRun,
  onInspect,
  onMoreParts,
  onReference,
  ...body
}: Props) {
  if (row.kind === "tool-run" || row.kind === "read-pack") {
    return (
      <article
        ref={measure}
        data-index={item.index}
        data-row={row.id}
        data-transcript-item={row.anchorId}
        data-tool-member={row.kind === "read-pack" ? "" : undefined}
        className="timeline-entry tool-entry"
        style={{ transform: `translateY(${item.start}px)` }}
      >
        {row.kind === "tool-run" ? (
          <ToolRunHeader run={row} onToggle={() => onExpandRun(row)} />
        ) : (
          <FileReadPack pack={row} onInspect={onInspect} />
        )}
      </article>
    );
  }
  const justTools = row.entry && toolOnly(row.entry);
  const followsTool =
    previous && ("anchorId" in previous || (previous.entry && toolOnly(previous.entry)));
  const author = messageAuthor(row, child);
  const itemId = historyId(row);
  return (
    <article
      ref={measure}
      data-index={item.index}
      data-row={row.id}
      data-transcript-item={row.kind === "delivery" ? undefined : itemId}
      data-delivery-row={row.deliveryKey}
      data-question-row={row.id !== itemId ? row.id : undefined}
      data-live-item={row.kind === "live" ? "" : undefined}
      data-tool-member={row.grouped ? "" : undefined}
      data-after-tools={followsTool && !justTools ? "" : undefined}
      className={`timeline-entry ${justTools ? "tool-entry" : author ? "user-entry" : "agent-entry"}`}
      style={{ transform: `translateY(${item.start}px)` }}
    >
      {!justTools && <ItemHeading row={row} author={author} provider={provider} />}
      <div className="message-body stack">
        {generation && (
          <ItemBody
            key={generation}
            {...body}
            generation={generation}
            entry={row.entry}
            delivery={row.delivery}
            provisional={row.provisional}
            onMoreParts={(cursor) => onMoreParts(itemId, row.id, cursor)}
            onReference={(reference) => onReference(row.id, reference)}
          />
        )}
      </div>
    </article>
  );
}
