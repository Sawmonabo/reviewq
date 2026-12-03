import { useState } from "react";
import { agentSentence, providers } from "../../../api/providers";
import { uninstallReviewQ } from "../../../api/system";
import { Modal } from "../../../components/Modal";
import { Notice } from "../../../components/Notice";
import { Wordmark } from "../../../components/Wordmark";
import { DraftsLine } from "./DraftsLine";
import { afterLostReply } from "./lost-reply";
import { markUninstallStarted } from "./uninstall-state";

export function UninstallDialog({
  dataSize,
  onClose,
}: {
  readonly dataSize: string | undefined;
  readonly onClose: () => void;
}) {
  const [deleteData, setDeleteData] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const lists = providers();

  async function uninstall() {
    setBusy(true);
    setError(undefined);
    const failure = await afterLostReply(
      () => uninstallReviewQ({ deleteData }),
      markUninstallStarted,
    );
    if (failure === undefined) return;
    setError(failure);
    setBusy(false);
  }

  return (
    <Modal
      title="Uninstall ReviewQ?"
      heading={
        <>
          Uninstall{" "}
          <span className="title-name">
            <Wordmark />?
          </span>
        </>
      }
      className="settings-confirm"
      onClose={onClose}
      busy={busy}
      footer={
        <>
          <button type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className="settings-danger"
            disabled={busy}
            onClick={() => void uninstall()}
          >
            {deleteData ? "Uninstall and delete data" : "Uninstall"}
          </button>
        </>
      }
    >
      <div className="stack">
        <p>
          Removes the background service, the <code>reviewq</code> command, and the{" "}
          {`${agentSentence(lists, (agent) => `${agent.shortName} ${agent.addOn}`)}.`}
        </p>
        <div>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={deleteData}
              disabled={busy}
              onChange={(event) => setDeleteData(event.currentTarget.checked)}
            />
            Also delete my data{dataSize && ` (${dataSize})`}
          </label>
          <p className="meta settings-check-hint">
            {`Reviews, reports, settings and saved ${lists.gitHosting.name} and ${lists.issueTracker.shortName} tokens.`}
            <br />
            Leave this unticked to reinstall later and keep everything.
          </p>
        </div>
        <p className="meta">
          {`Your ${agentSentence(lists, (agent) => agent.shortName)} conversations and your ${lists.gitHosting.name} merge requests are not touched.`}
        </p>
        <DraftsLine />
        {error && <Notice>{error}</Notice>}
      </div>
    </Modal>
  );
}
