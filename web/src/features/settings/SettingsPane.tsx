import { useRef } from "react";
import { readSettings } from "../../api/settings";
import type { SettingsView } from "../../api/generated/settings";
import { ModalFrame } from "../../components/ModalFrame";
import { Loading } from "../../components/Loading";
import { Notice } from "../../components/Notice";
import { Wordmark } from "../../components/Wordmark";
import type { Appearance } from "../../hooks/useAppearance";
import { useResource } from "../../hooks/useResource";
import { AgentPreferences } from "./AgentPreferences";
import { AppearancePage } from "./AppearancePage";
import { ConnectionsPage } from "./ConnectionsPage";
import { Repositories } from "./Repositories";
import { SettingsConfirm } from "./SettingsConfirm";
import { SettingsNavigation } from "./SettingsNavigation";
import { SettingsPage } from "./SettingsPage";
import { useSettingsPage } from "./useSettingsPage";
import { TeamBoards } from "./TeamBoards";
import { TeamReviewers } from "./TeamReviewers";
import { SystemPage } from "./system/SystemPage";
import { useSettingsEditor } from "./useSettingsEditor";
import type { SettingsFooterState } from "./useSettingsEditor";
import "./settings.css";

type Props = {
  readonly onClose: () => void;
  readonly onSave: () => void;
  readonly appearance: Appearance;
  readonly onAppearance: (appearance: Appearance) => void;
};

const settingsMark = (
  <span className="settings-heading-mark" aria-hidden="true">
    <span>/</span>
    <Wordmark className="settings-wordmark" />
  </span>
);

const footerTexts: Record<SettingsFooterState, string> = {
  saving: "Saving…",
  page_dirty: "Unsaved changes",
  saved_here: "Changes saved",
  dirty_elsewhere: "Unsaved changes on another page",
  clean: "",
};

export default function SettingsPane(props: Props) {
  const read = useResource("settings", readSettings, [{ kind: "settings" }]);
  if (read.data) return <SettingsEditor {...props} initial={read.data} />;
  return (
    <UnavailableWorkspace
      {...props}
      pending={read.pending}
      error={read.error}
      onRetry={read.retry}
    />
  );
}

function UnavailableWorkspace({
  onClose,
  appearance,
  onAppearance,
  pending,
  error,
  onRetry,
}: Props & {
  readonly pending: boolean;
  readonly error: string | undefined;
  readonly onRetry: () => void;
}) {
  const { active, select } = useSettingsPage();
  return (
    <ModalFrame
      title="Settings"
      headingMark={settingsMark}
      className="settings-pane"
      onClose={onClose}
    >
      <div className="settings-layout">
        <SettingsNavigation active={active} onSelect={select} />
        <div className="modal-body settings-body">
          <SettingsPage page={active} active={active}>
            {active === "appearance" ? (
              <AppearancePage appearance={appearance} onChange={onAppearance} />
            ) : active === "system" ? (
              <SystemPage />
            ) : pending ? (
              <Loading label="Loading workspace settings…" />
            ) : (
              <Notice retry={onRetry}>{error}</Notice>
            )}
          </SettingsPage>
        </div>
      </div>
    </ModalFrame>
  );
}

function SettingsEditor({
  initial,
  onClose,
  onSave,
  appearance,
  onAppearance,
}: Props & { readonly initial: SettingsView }) {
  const errorSummary = useRef<HTMLDivElement>(null);
  const form = useRef<HTMLFormElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const editor = useSettingsEditor(initial, onSave, onClose, { errorSummary, form, scroller });
  const {
    active,
    snapshot,
    draft,
    tokens,
    busy,
    catalog,
    credentialEpoch,
    wrongScope,
    origins,
    hosting,
    savedGitHostingToken,
    sameGitHostingAccount,
    pageDirty,
    saveArea,
    stale,
    scoped,
    select,
    openCatalog,
  } = editor;

  return (
    <ModalFrame
      title="Settings"
      className="settings-pane"
      headingMark={settingsMark}
      onClose={editor.close}
      busy={busy}
    >
      <div className="settings-layout">
        <SettingsNavigation active={active} onSelect={select} />
        <div className="modal-body settings-body" ref={scroller}>
          <form
            id="workspace-settings"
            ref={form}
            className="stack"
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              void editor.save();
            }}
          >
            {editor.notice && (
              <div ref={errorSummary} tabIndex={-1} role="alert">
                <Notice>{editor.notice}</Notice>
              </div>
            )}
            {stale && (
              <div className="notice">
                <span>Workspace settings changed in another tab.</span>
                <button type="button" disabled={busy} onClick={editor.reloadSaved}>
                  {editor.workspaceDirty
                    ? "Discard workspace edits and reload"
                    : "Load saved settings"}
                </button>
              </div>
            )}
            <SettingsPage page="connections" active={active}>
              <ConnectionsPage
                snapshot={snapshot}
                draft={draft}
                tokens={tokens}
                testing={editor.testing}
                verified={editor.verified}
                errors={editor.errors}
                busy={busy}
                onConnection={editor.setConnection}
                onToken={editor.setToken}
                onCheck={(provider) => void editor.check(provider)}
                onDisconnect={editor.askDisconnect}
              />
            </SettingsPage>
            <SettingsPage
              page="scope"
              active={active}
              action={
                <button
                  type="button"
                  id="settings-add-board"
                  aria-haspopup="dialog"
                  disabled={busy || stale}
                  onClick={(event) => {
                    event.currentTarget.focus({ preventScroll: true });
                    openCatalog("scope");
                  }}
                >
                  + Add board
                </button>
              }
            >
              <TeamBoards
                key={`team-boards:${snapshot.settingsRevision}:${credentialEpoch.jira ?? 0}`}
                boards={draft.boards}
                browsing={catalog === "scope"}
                onDismissCatalog={editor.dismissCatalog}
                active={active === "scope" && !wrongScope.jira}
                repositories={draft.repositories}
                connection={scoped("jira")}
                connectionEpoch={credentialEpoch.jira ?? 0}
                disabled={busy || wrongScope.jira}
                showErrors={editor.showScopeErrors}
                onAdd={editor.addBoards}
                onChange={editor.changeBoard}
                onRemove={editor.removeBoard}
                onRepositories={() => select("repositories")}
              />
              <TeamReviewers
                key={`reviewers:${credentialEpoch.gitlab ?? 0}`}
                active={active === "scope"}
                browsing={catalog === "reviewers"}
                connection={scoped("gitlab")}
                connectionEpoch={credentialEpoch.gitlab ?? 0}
                suggestReviewers={savedGitHostingToken}
                savedConnection={
                  sameGitHostingAccount
                    ? {
                        expectedRevision: snapshot.settingsRevision,
                        provider: "gitlab",
                        connection: { origin: hosting.origin ?? "" },
                        token: { action: "keep" },
                      }
                    : undefined
                }
                savedIds={snapshot.additionalReviewerIds}
                ids={draft.additionalReviewerIds}
                canLookUp={Boolean(tokens.gitlab && origins.gitlab) || savedGitHostingToken}
                disabled={busy || stale}
                onChange={editor.setReviewerIds}
                onConnections={() => select("connections")}
                onBrowse={() => openCatalog("reviewers")}
                onDismissCatalog={editor.dismissCatalog}
              />
            </SettingsPage>
            <SettingsPage
              page="repositories"
              active={active}
              action={
                <button
                  type="button"
                  id="settings-add-repository"
                  aria-haspopup="dialog"
                  disabled={busy || stale}
                  onClick={(event) => {
                    event.currentTarget.focus({ preventScroll: true });
                    openCatalog("repositories");
                  }}
                >
                  + Add repository
                </button>
              }
            >
              <Repositories
                key={`repositories:${snapshot.settingsRevision}:${credentialEpoch.gitlab ?? 0}`}
                boards={draft.boards}
                repositories={draft.repositories}
                gitHostingDraft={draft.gitlab}
                browsing={catalog === "repositories" && active === "repositories"}
                onDismissCatalog={editor.dismissCatalog}
                connection={scoped("gitlab")}
                connectionEpoch={credentialEpoch.gitlab ?? 0}
                disabled={busy || wrongScope.gitlab}
                onAdd={editor.addRepositories}
                onChange={editor.changeRepository}
                onRemove={editor.removeRepository}
                onMembership={editor.setMembership}
              />
            </SettingsPage>
            <SettingsPage page="agents" active={active}>
              <AgentPreferences preferences={editor.preferences} disabled={busy} />
            </SettingsPage>
            <SettingsPage page="appearance" active={active}>
              <AppearancePage appearance={appearance} onChange={onAppearance} />
            </SettingsPage>
            <SettingsPage page="system" active={active}>
              {active === "system" && <SystemPage />}
            </SettingsPage>
          </form>
        </div>
      </div>
      <footer>
        <span className="settings-footer-workspace">Workspace settings</span>
        <p role="status">{footerTexts[editor.footer]}</p>
        {pageDirty && (
          <button
            type="submit"
            form="workspace-settings"
            className="primary"
            disabled={busy || (saveArea === "workspace" && (Boolean(catalog) || stale))}
          >
            Save changes
          </button>
        )}
        <kbd aria-hidden="true">Esc</kbd>
      </footer>
      <SettingsConfirm editor={editor} />
    </ModalFrame>
  );
}
