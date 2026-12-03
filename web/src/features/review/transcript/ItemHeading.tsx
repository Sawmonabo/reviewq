import type { HostProviderDto } from "../../../api/generated/sessions";
import { agentShortLabel } from "../../../api/providers";
import { deliveryLabels, pendingDelivery } from "../delivery-labels";
import { AgentMark } from "./AgentMark";
import { ItemTime } from "./ItemTime";
import type { Author, MessageRow } from "./message-author";

export function ItemHeading({
  row,
  author,
  provider,
}: {
  readonly row: MessageRow;
  readonly author: Author | undefined;
  readonly provider: HostProviderDto;
}) {
  const timestamp = row.entry?.timestamp ?? row.delivery?.createdAt;
  return (
    <header className="timeline-message-heading">
      <span className="timeline-symbol" aria-hidden="true">
        {author?.symbol ?? <AgentMark provider={provider} />}
      </span>
      <strong>{author?.label ?? agentShortLabel(provider)}</strong>
      {timestamp && <ItemTime timestamp={timestamp} delivery={!row.entry?.timestamp} />}
      {row.delivery && (!row.entry || !pendingDelivery(row.delivery.state)) && (
        <span className="delivery-status" data-state={row.delivery.state}>
          {deliveryLabels[row.delivery.state]}
        </span>
      )}
      {row.provisional !== undefined && <span className="badge green">Working</span>}
    </header>
  );
}
