import { useState, useSyncExternalStore } from "react";
import { Empty } from "../../components/Empty";
import { Modal } from "../../components/Modal";
import { Notice } from "../../components/Notice";
import type { Edit, Open, Retriable } from "./launch-actions";
import { retry } from "./launch-actions";
import { LaunchReceiptCard } from "./LaunchReceiptCard";
import { LaunchRows } from "./LaunchRows";
import { pendingLaunches, watchPendingLaunches } from "./pending-launches";
import { useKeptLaunches } from "./useKeptLaunches";
import { useLaunchRowStates } from "./useLaunchRowStates";

export function LaunchReceipts({
  onOpen,
  onEdit,
  onClose,
}: {
  readonly onOpen: Open;
  readonly onEdit: Edit;
  readonly onClose: () => void;
}) {
  const pending = useSyncExternalStore(watchPendingLaunches, pendingLaunches);
  const { rows, drop, replace } = useKeptLaunches(pending);
  const [statuses, report] = useLaunchRowStates();
  const [notice, setNotice] = useState<string>();
  function retryRow(item: Retriable) {
    const held = retry(item, (attempt) => replace(item.submissionId, attempt.item));
    if (held) setNotice(held);
  }
  return (
    <Modal title="Pending launches" onClose={onClose}>
      {notice && <Notice>{notice}</Notice>}
      {rows.length === 0 ? (
        <Empty title="No pending launches" />
      ) : (
        <LaunchRows statuses={rows.flatMap((item) => statuses.get(item.submissionId) ?? [])}>
          {rows.map((item) => (
            <LaunchReceiptCard
              key={item.submissionId}
              item={item}
              onOpen={onOpen}
              onStatus={report}
              onGone={() => drop(item.submissionId)}
              onRetry={retryRow}
              onEdit={onEdit}
            />
          ))}
        </LaunchRows>
      )}
    </Modal>
  );
}
