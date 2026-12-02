import { useContext } from "react";
import { Notice } from "../../../components/Notice";
import { WorkspaceRecoveryContext } from "../../../hooks/useWorkspaceRecovery";
import { formatTime, readable } from "../../../lib/presentation";

type Status = {
  readonly error: string | undefined;
  readonly connectionError: boolean;
  readonly updated: number | undefined;
  readonly online: boolean;
  readonly availability: string | undefined;
};

export function TranscriptStatus({
  status,
  onRetry,
  onReconnect,
}: {
  readonly status: Status;
  readonly onRetry: () => void;
  readonly onReconnect: () => void;
}) {
  const outage = useContext(WorkspaceRecoveryContext)?.outage;
  const showError = status.error && (!outage || !status.connectionError);
  return (
    <>
      {showError && (
        <Notice retry={onRetry}>
          {status.error}
          {status.updated && <> · Last confirmed {formatTime(status.updated)}</>}
        </Notice>
      )}
      {!status.online && !outage && !showError && (
        <Notice retry={onReconnect}>
          Conversation updates paused
          {status.updated ? " · Last confirmed " + formatTime(status.updated) : ""}.
        </Notice>
      )}
      {status.availability && status.availability !== "available" && (
        <Notice>
          {status.availability === "partial"
            ? "Only part of this conversation is available."
            : "History · " + readable(status.availability)}
        </Notice>
      )}
    </>
  );
}
