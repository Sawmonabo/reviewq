import { Modal } from "../../components/Modal";
import type { useSettingsEditor } from "./useSettingsEditor";

export function SettingsConfirm({
  editor,
}: {
  readonly editor: ReturnType<typeof useSettingsEditor>;
}) {
  const { scopeReset, confirm, busy } = editor;
  return (
    <>
      {scopeReset && (
        <Modal
          title={
            scopeReset.provider === "gitlab"
              ? "Use a different GitLab address?"
              : "Use a different Jira site?"
          }
          className="settings-confirm"
          onClose={editor.cancelScopeReset}
          footer={
            <>
              <button type="button" onClick={editor.cancelScopeReset}>
                Cancel
              </button>
              <button type="button" className="primary" onClick={editor.confirmScopeReset}>
                {scopeReset.provider === "gitlab" ? "Clear GitLab scope" : "Clear Jira boards"}
              </button>
            </>
          }
        >
          <p className="meta">
            {scopeReset.provider === "gitlab"
              ? "This clears tracked repositories and team reviewers from your draft and removes repository links from Jira boards."
              : "This clears tracked boards and their review settings from your draft."}
          </p>
        </Modal>
      )}
      {confirm && (
        <Modal
          title={
            confirm.kind === "discard"
              ? "Discard workspace changes?"
              : `Disconnect ${confirm.provider === "gitlab" ? "GitLab" : "Jira Cloud"}?`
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
