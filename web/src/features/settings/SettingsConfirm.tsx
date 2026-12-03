import { connectionKey, providers } from "../../api/providers";
import { Modal } from "../../components/Modal";
import { connectionInfo, urlField } from "./connection-values";
import type { useSettingsEditor } from "./useSettingsEditor";

export function SettingsConfirm({
  editor,
}: {
  readonly editor: ReturnType<typeof useSettingsEditor>;
}) {
  const { scopeReset, confirm, busy } = editor;
  const lists = providers();
  const { gitHosting, issueTracker } = lists;
  const resetHosting = scopeReset?.provider === connectionKey(gitHosting);
  const reset = scopeReset && connectionInfo(lists, scopeReset.provider);
  const disconnected =
    confirm?.kind === "disconnect" ? connectionInfo(lists, confirm.provider) : undefined;
  return (
    <>
      {scopeReset && (
        <Modal
          title={`Use a different ${(reset && urlField(reset)?.label) ?? reset?.name}?`}
          className="settings-confirm"
          onClose={editor.cancelScopeReset}
          footer={
            <>
              <button type="button" onClick={editor.cancelScopeReset}>
                Cancel
              </button>
              <button type="button" className="primary" onClick={editor.confirmScopeReset}>
                {resetHosting
                  ? `Clear ${gitHosting.name} scope`
                  : `Clear ${issueTracker.shortName} boards`}
              </button>
            </>
          }
        >
          <p className="meta">
            {resetHosting
              ? `This clears tracked repositories and team reviewers from your draft and removes repository links from ${issueTracker.shortName} boards.`
              : "This clears tracked boards and their review settings from your draft."}
          </p>
        </Modal>
      )}
      {confirm && (
        <Modal
          title={
            confirm.kind === "discard"
              ? "Discard workspace changes?"
              : `Disconnect ${disconnected?.name}?`
          }
          className="settings-confirm"
          onClose={editor.cancelDialog}
          busy={busy}
          footer={
            <>
              <button type="button" disabled={busy} onClick={editor.cancelDialog}>
                {confirm.kind === "discard" ? "Keep editing" : "Keep connection"}
              </button>
              <button
                type="button"
                className="primary"
                disabled={busy}
                onClick={editor.confirmDialog}
              >
                {confirm.kind === "discard" ? "Discard changes" : "Confirm disconnect"}
              </button>
            </>
          }
        >
          <p className="meta">
            {confirm.kind === "discard"
              ? "Appearance preferences are already applied."
              : "Future source checks will pause. Existing review history stays accessible."}
          </p>
        </Modal>
      )}
    </>
  );
}
