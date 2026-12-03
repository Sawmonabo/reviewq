import { useEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import { ApiResponseError } from "../../api/client";
import { disconnectSettings, readSettings, saveSettings, testConnection } from "../../api/settings";
import type {
  CatalogItem,
  Identity,
  Provider,
  SaveSettingsBoardScope,
  SaveSettingsRepositoryBinding,
  SettingsDraft,
  SettingsView,
  TokenInput,
} from "../../api/generated/settings";
import { describeError } from "../../lib/presentation";
import {
  boardIncludesRepository,
  clearProviderScope,
  draftOrigins,
  settingsFocus,
  sourceOrigin,
  toggleMembership,
} from "./scope-draft";
import type { ScopeOrigins } from "./scope-draft";
import { useSettingsPage } from "./useSettingsPage";
import type { Page } from "./settings-pages";
import type { VerifiedBoard } from "./TeamBoards";
import { useAgentPreferences } from "./useAgentPreferences";

type Editor = {
  readonly snapshot: SettingsView;
  readonly draft: SettingsDraft;
  readonly tokens: Record<Provider, string>;
  readonly scopeOrigins: ScopeOrigins;
};

type Picker = "scope" | "repositories" | "reviewers";

type ScopeReset = { readonly provider: Provider; readonly picker: Picker | undefined };

type Confirmation =
  { readonly kind: "discard" } | { readonly kind: "disconnect"; readonly provider: Provider };

// Which save the open page's button makes; pages without one save nothing.
type SaveArea = "workspace" | "agents" | undefined;

// The editor's elements: the error line it focuses, the form it checks and the page scroller.
type EditorElements = {
  readonly errorSummary: RefObject<HTMLDivElement | null>;
  readonly form: RefObject<HTMLFormElement | null>;
  readonly scroller: RefObject<HTMLDivElement | null>;
};

export type SettingsFooterState =
  "saving" | "page_dirty" | "saved_here" | "dirty_elsewhere" | "clean";

export function useSettingsEditor(
  initial: SettingsView,
  onSave: () => void,
  onClose: () => void,
  { errorSummary, form, scroller }: EditorElements,
) {
  const [editor, setEditor] = useState(() => fromSaved(initial));
  const page = useSettingsPage();
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState<Provider>();
  const [confirm, setConfirm] = useState<Confirmation>();
  const [verified, setVerified] = useState<Partial<Record<Provider, Identity>>>({});
  const [errors, setErrors] = useState<Partial<Record<Provider, string>>>({});
  const [notice, setNotice] = useState<string>();
  const [credentialEpoch, setCredentialEpoch] = useState<Partial<Record<Provider, number>>>({});
  const [conflict, setConflict] = useState<SettingsView>();
  const [saved, setSaved] = useState<Exclude<SaveArea, undefined>>();
  const [catalog, setCatalog] = useState<Picker>();
  const [scopeReset, setScopeReset] = useState<ScopeReset>();
  const [showScopeErrors, setShowScopeErrors] = useState(false);
  const preferences = useAgentPreferences();
  const tests = useRef<Partial<Record<Provider, AbortController>>>({});
  const positions = useRef<Partial<Record<Page, number>>>({});
  const pending = useRef(false);
  const { active } = page;
  const { snapshot, draft, tokens } = editor;
  const origins = draftOrigins(draft);
  const wrongScope = {
    gitlab:
      Boolean(draft.repositories.length || draft.additionalReviewerIds.length) &&
      origins.gitlab !== editor.scopeOrigins.gitlab,
    jira: Boolean(draft.boards.length) && origins.jira !== editor.scopeOrigins.jira,
  };
  const hosting = snapshot.connections.gitlab;
  const savedGitHosting =
    hosting.configured && !wrongScope.gitlab && origins.gitlab === sourceOrigin(hosting.origin);
  const savedGitHostingToken = savedGitHosting && !tokens.gitlab;
  const sameGitHostingAccount =
    savedGitHostingToken ||
    (savedGitHosting && Boolean(verified.gitlab && verified.gitlab.id === hosting.identity?.id));
  const workspaceDirty =
    Object.values(tokens).some(Boolean) ||
    JSON.stringify(draft) !== JSON.stringify(fromSaved(snapshot).draft);
  const dirty = workspaceDirty || preferences.dirty;
  const saveArea: SaveArea =
    active === "appearance" || active === "system"
      ? undefined
      : active === "agents"
        ? active
        : "workspace";
  const pageDirty =
    saveArea === "workspace" ? workspaceDirty : saveArea === "agents" && preferences.dirty;
  const footer: SettingsFooterState = busy
    ? "saving"
    : pageDirty
      ? "page_dirty"
      : saved === saveArea && saved
        ? "saved_here"
        : dirty
          ? "dirty_elsewhere"
          : "clean";
  const newest =
    conflict && BigInt(conflict.settingsRevision) > BigInt(initial.settingsRevision)
      ? conflict
      : initial;
  const stale = BigInt(newest.settingsRevision) > BigInt(snapshot.settingsRevision);

  useEffect(() => {
    const activeTests = tests.current;
    return () => {
      for (const controller of Object.values(activeTests)) controller.abort();
    };
  }, []);

  function select(next: Page) {
    if (next === active) return;
    if (scroller.current) positions.current[active] = scroller.current.scrollTop;
    page.select(next);
    requestAnimationFrame(() => {
      if (scroller.current) scroller.current.scrollTop = positions.current[next] ?? 0;
    });
  }

  function openCatalog(picker: Picker) {
    const provider = picker === "scope" ? "jira" : "gitlab";
    if (wrongScope[provider]) askScopeReset(provider, picker);
    else setCatalog(picker);
  }

  function askScopeReset(provider: Provider, picker?: Picker) {
    if (!origins[provider]) {
      select("connections");
      setNotice(
        `Enter a valid ${provider === "jira" ? "Jira site" : "GitLab address"} to configure its scope.`,
      );
      requestAnimationFrame(() => errorSummary.current?.focus());
      return;
    }
    setScopeReset({ provider, picker });
  }

  function edit(update: (current: SettingsDraft) => SettingsDraft, provider?: Provider) {
    setEditor((previous) => ({
      ...previous,
      draft: update(previous.draft),
      scopeOrigins: provider
        ? { ...previous.scopeOrigins, [provider]: draftOrigins(previous.draft)[provider] }
        : previous.scopeOrigins,
    }));
    setSaved(undefined);
  }

  function cancelTests() {
    for (const controller of Object.values(tests.current)) controller.abort();
    setTesting(undefined);
    setVerified({});
    setErrors({});
  }

  function connectionChanged(provider: Provider) {
    setCredentialEpoch((previous) => ({ ...previous, [provider]: (previous[provider] ?? 0) + 1 }));
    tests.current[provider]?.abort();
    setTesting((value) => (value === provider ? undefined : value));
    setVerified((previous) => ({ ...previous, [provider]: undefined }));
    setErrors((previous) => ({ ...previous, [provider]: undefined }));
  }

  function scoped(provider: Provider) {
    return {
      expectedRevision: snapshot.settingsRevision,
      provider,
      connection: draft[provider],
      token: tokenInput(tokens[provider]),
    };
  }

  async function check(provider: Provider) {
    tests.current[provider]?.abort();
    const controller = new AbortController();
    tests.current[provider] = controller;
    setTesting(provider);
    try {
      const { data } = await testConnection(scoped(provider), controller.signal);
      if (!controller.signal.aborted && data.provider === provider) {
        setVerified((previous) => ({ ...previous, [provider]: data.identity }));
        setErrors((previous) => ({ ...previous, [provider]: undefined }));
      }
    } catch (error) {
      if (!controller.signal.aborted)
        setErrors((previous) => ({ ...previous, [provider]: describeError(error) }));
    } finally {
      if (!controller.signal.aborted) setTesting(undefined);
    }
  }

  function addBoards(items: readonly VerifiedBoard[]) {
    const boards: SaveSettingsBoardScope[] = items.map((item) => ({
      boardId: item.id,
      scopeId: crypto.randomUUID(),
      name: item.label,
      type: item.boardType,
      enabled: true,
      jiraProjectKeys: [],
      projectIds: [],
      reviewStatusIds: [],
      storyPointsField: null,
      teamFilterId: null,
    }));
    edit(
      (previous) => ({
        ...previous,
        boards: [
          ...previous.boards,
          ...boards.filter(
            (board) => !previous.boards.some((known) => known.boardId === board.boardId),
          ),
        ],
      }),
      "jira",
    );
    if (boards[0]) settingsFocus(`settings-board-${boards[0].boardId}`);
  }

  function addRepositories(items: readonly CatalogItem[]) {
    const repositories: SaveSettingsRepositoryBinding[] = [];
    for (const item of items) {
      if (!item.path) throw new Error("GitLab did not return the repository path.");
      repositories.push({
        projectId: item.id,
        path: item.path,
        boardSelection: "selected",
        checkout: null,
        defaultSkills: {},
      });
    }
    edit(
      (previous) => ({
        ...previous,
        repositories: [
          ...previous.repositories,
          ...repositories.filter(
            (repo) => !previous.repositories.some((known) => known.projectId === repo.projectId),
          ),
        ],
      }),
      "gitlab",
    );
    if (repositories[0]) settingsFocus(`settings-repository-${repositories[0].projectId}`);
  }

  function setMembership(scopeId: string, projectId: string, include: boolean) {
    edit((previous) => ({
      ...previous,
      boards: previous.boards.map((board) =>
        board.scopeId === scopeId
          ? { ...board, projectIds: toggleMembership(board.projectIds, projectId, include) }
          : board,
      ),
    }));
  }

  async function save(disconnect?: Provider) {
    const saveWorkspace = Boolean(disconnect) || saveArea === "workspace";
    if (pending.current || (!disconnect && (!pageDirty || (saveWorkspace && (catalog || stale))))) {
      return;
    }
    setNotice(undefined);
    setSaved(undefined);
    if (!disconnect && saveWorkspace) {
      const invalid = form.current?.querySelector<HTMLInputElement>(
        "#settings-page-connections input:invalid",
      );
      if (invalid) {
        select("connections");
        setNotice(invalid.validationMessage);
        requestAnimationFrame(() => invalid.focus());
        return;
      }
      if (wrongScope.gitlab || wrongScope.jira) {
        askScopeReset(wrongScope.gitlab ? "gitlab" : "jira");
        return;
      }
      setShowScopeErrors(true);
      const missing = draft.boards.find(
        (board) =>
          board.enabled &&
          (!board.reviewStatusIds.length ||
            !draft.repositories.some((repo) => boardIncludesRepository(board, repo))),
      );
      if (missing) {
        if (!missing.reviewStatusIds.length) {
          select("scope");
          setNotice(`${missing.name} needs at least one review status.`);
          settingsFocus(`settings-board-${missing.boardId}`);
        } else {
          select("repositories");
          setNotice(`Include ${missing.name} under Jira boards for at least one repository.`);
          settingsFocus(
            draft.repositories[0]
              ? `settings-repository-${draft.repositories[0].projectId}`
              : "settings-add-repository",
          );
        }
        return;
      }
    }
    pending.current = true;
    setBusy(true);
    try {
      if (disconnect) {
        const { data } = await disconnectSettings({
          provider: disconnect,
          expectedRevision: snapshot.settingsRevision,
        });
        const next = fromSaved(data);
        setEditor({
          ...next,
          scopeOrigins: editor.scopeOrigins,
          draft: { ...draft, [disconnect]: next.draft[disconnect] },
          tokens: { ...tokens, [disconnect]: "" },
        });
        onSave();
      } else if (saveWorkspace) {
        const { data } = await saveSettings({
          expectedRevision: snapshot.settingsRevision,
          draft,
          tokens: { gitlab: tokenInput(tokens.gitlab), jira: tokenInput(tokens.jira) },
        });
        setEditor(fromSaved(data));
        onSave();
      } else {
        await preferences.save();
      }
      if (saveWorkspace) {
        cancelTests();
        setConflict(undefined);
        setShowScopeErrors(false);
      }
      setConfirm(undefined);
      setSaved(saveWorkspace ? "workspace" : "agents");
    } catch (error) {
      setConfirm(undefined);
      setNotice(describeError(error));
      if (
        saveWorkspace &&
        error instanceof ApiResponseError &&
        ["conflict", "stale_revision"].includes(error.code)
      ) {
        try {
          setConflict((await readSettings(AbortSignal.timeout(10000))).data);
        } catch {
          // Keep the draft available for retry.
        }
      }
      requestAnimationFrame(() => errorSummary.current?.focus());
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }

  function close() {
    if (busy) return;
    if (dirty) setConfirm({ kind: "discard" });
    else onClose();
  }

  function reloadSaved() {
    setEditor(fromSaved(newest));
    setConflict(undefined);
    setNotice(undefined);
    cancelTests();
    setShowScopeErrors(false);
  }

  function setToken(provider: Provider, value: string) {
    connectionChanged(provider);
    setEditor((previous) => ({
      ...previous,
      tokens: { ...previous.tokens, [provider]: value },
    }));
    setSaved(undefined);
  }

  function setConnection<P extends Provider>(provider: P, values: SettingsDraft[P]) {
    connectionChanged(provider);
    edit((current) => ({ ...current, [provider]: values }));
  }

  function confirmScopeReset() {
    if (!scopeReset) return;
    edit((previous) => clearProviderScope(previous, scopeReset.provider), scopeReset.provider);
    setCatalog(scopeReset.picker);
    setScopeReset(undefined);
  }

  function confirmDialog() {
    if (confirm?.kind === "discard") onClose();
    else if (confirm) void save(confirm.provider);
  }

  function changeBoard(board: SaveSettingsBoardScope) {
    edit((previous) => ({
      ...previous,
      boards: previous.boards.map((item) => (item.scopeId === board.scopeId ? board : item)),
    }));
  }

  function removeBoard(scopeId: string) {
    edit((previous) => ({
      ...previous,
      boards: previous.boards.filter((board) => board.scopeId !== scopeId),
    }));
  }

  function setReviewerIds(ids: string[]) {
    edit(
      (previous) => ({ ...previous, additionalReviewerIds: ids }),
      catalog === "reviewers" ? "gitlab" : undefined,
    );
  }

  function changeRepository(repo: SaveSettingsRepositoryBinding) {
    edit((previous) => ({
      ...previous,
      repositories: previous.repositories.map((item) =>
        item.projectId === repo.projectId ? repo : item,
      ),
    }));
  }

  function removeRepository(projectId: string) {
    edit((previous) => ({
      ...previous,
      repositories: previous.repositories.filter((item) => item.projectId !== projectId),
      boards: previous.boards.map((board) => ({
        ...board,
        projectIds: board.projectIds.filter((id) => id !== projectId),
      })),
    }));
  }

  return {
    active,
    snapshot,
    draft,
    tokens,
    busy,
    testing,
    verified,
    errors,
    notice,
    credentialEpoch,
    catalog,
    scopeReset,
    confirm,
    showScopeErrors,
    preferences,
    origins,
    wrongScope,
    hosting,
    savedGitHostingToken,
    sameGitHostingAccount,
    workspaceDirty,
    pageDirty,
    saveArea,
    footer,
    stale,
    scoped,
    select,
    openCatalog,
    check,
    addBoards,
    addRepositories,
    setMembership,
    save,
    close,
    reloadSaved,
    setToken,
    setConnection,
    dismissCatalog: () => setCatalog(undefined),
    confirmScopeReset,
    cancelScopeReset: () => setScopeReset(undefined),
    confirmDialog,
    cancelDialog: () => setConfirm(undefined),
    askDisconnect: (provider: Provider) => setConfirm({ kind: "disconnect", provider }),
    changeBoard,
    removeBoard,
    setReviewerIds,
    changeRepository,
    removeRepository,
  };
}

function fromSaved(snapshot: SettingsView): Editor {
  return {
    snapshot,
    tokens: { gitlab: "", jira: "" },
    scopeOrigins: {
      gitlab: sourceOrigin(snapshot.connections.gitlab.origin),
      jira: sourceOrigin(snapshot.connections.jira.site),
    },
    draft: {
      gitlab: { origin: snapshot.connections.gitlab.origin ?? "" },
      jira: {
        site: snapshot.connections.jira.site ?? "",
        email: snapshot.connections.jira.email ?? "",
        tokenType: snapshot.connections.jira.tokenType ?? "unscoped",
      },
      additionalReviewerIds: snapshot.additionalReviewerIds,
      boards: snapshot.boards,
      repositories: snapshot.repositories,
    },
  };
}

function tokenInput(value: string): TokenInput {
  return value ? { action: "replace", value } : { action: "keep" };
}
