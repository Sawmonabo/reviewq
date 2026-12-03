import { useState, useSyncExternalStore } from "react";
import type { Tab } from "../api/generated/notifications";
import { Modal } from "../components/Modal";
import { Notice } from "../components/Notice";
import { draftContent, draftRoute } from "../lib/draft-keys";
import type { DraftStore } from "../lib/drafts";
import { describeError } from "../lib/presentation";

export function DraftDialog({
  drafts,
  onClose,
  onOpen,
}: {
  readonly drafts: DraftStore;
  readonly onClose: () => void;
  readonly onOpen: (review: string, run: string, tab: Tab) => void;
}) {
  const state = useSyncExternalStore(drafts.subscribe, drafts.getSnapshot);
  const [notice, setNotice] = useState<string>();
  return (
    <Modal title="Unsent drafts" onClose={onClose}>
      <div className="stack">
        <p className="meta">
          Drafts stay in this tab until they’re sent, discarded, or the page reloads.
        </p>
        {state.full && (
          <Notice>Draft storage full. Shorten or discard a draft to make room.</Notice>
        )}
        {notice && <Notice>{notice}</Notice>}
        {!state.entries.length && <p>No unsent drafts.</p>}
        {state.entries.map((draft) => {
          const target = draftRoute(draft.key);
          const text = draftContent(draft.key, draft.text);
          return (
            <div className="surface-card stack" key={draft.key}>
              <strong>{draft.label}</strong>
              <p className="meta truncate">{text}</p>
              <div className="actions">
                {target && (
                  <button
                    type="button"
                    onClick={() => onOpen(target.review, target.run, target.tab)}
                  >
                    Open draft target
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => {
                    void navigator.clipboard
                      .writeText(text)
                      .catch((error: unknown) => setNotice(describeError(error)));
                  }}
                >
                  Copy
                </button>
                <button
                  type="button"
                  onClick={() => {
                    if (window.confirm(`Discard unsent draft for ${draft.label}?`))
                      drafts.set(draft.key, draft.label, "");
                  }}
                >
                  Discard
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </Modal>
  );
}
