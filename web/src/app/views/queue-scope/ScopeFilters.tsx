import type { QueueFacets } from "../../../api/generated/queue";
import type { SettingsView } from "../../../api/generated/settings";
import { FilterPopover } from "../FilterPopover";
import { sprintModes } from "./filters";
import type { Selection, SprintMode } from "./filters";
import type { resolveQueueScope } from "./scope";
import { SprintOptions } from "./SprintOptions";
import "./scope.css";

type Scope = ReturnType<typeof resolveQueueScope>;
type Choice = { readonly id: string; readonly label: string };

const scopeKinds = {
  board: { label: "Board", popupLabel: "Choose team boards" },
  repo: { label: "Repo", popupLabel: "Choose repositories" },
} as const;

type ScopeKind = keyof typeof scopeKinds;

export function ScopeFilters({
  scope,
  settings,
  facets,
  loadingSprint,
  onChange,
  onSprint,
}: {
  readonly scope: Scope | undefined;
  readonly settings: SettingsView | undefined;
  readonly facets: QueueFacets | undefined;
  readonly loadingSprint: boolean;
  readonly onChange: (field: "boardIds" | "projectIds", ids: Selection) => void;
  readonly onSprint: (mode: SprintMode, pairs: readonly string[]) => void;
}) {
  const {
    boardIds = null,
    projectIds = null,
    sprint = "active",
    sprintPairs = [],
  } = scope?.filters ?? {};
  const disabled = settings?.mode !== "connected";
  const boards = scope?.boards.map((board) => ({ id: board.boardId, label: board.name })) ?? [];
  const repositories =
    scope?.repositories
      .map((repo) => ({ id: repo.projectId, label: repo.path }))
      .sort((left, right) => left.label.localeCompare(right.label)) ?? [];
  const sprintLabel =
    sprint === "selected" ? `${sprintPairs.length} selected` : sprintModes[sprint];
  return (
    <>
      <ScopeChoices
        kind="board"
        all="All team boards"
        options={boards}
        selected={boardIds}
        disabled={disabled || !boards.length}
        onChange={(ids) => onChange("boardIds", ids)}
      />
      <FilterPopover
        label="Sprint"
        value={sprintLabel}
        triggerLabel={`Sprint: ${sprintLabel}`}
        popupLabel="Choose queue sprints"
        popupClass="queue-scope-popup queue-sprints"
        disabled={disabled || !scope?.scrum.length}
      >
        {() => (
          <SprintOptions
            key={settings?.settingsRevision}
            mode={sprint}
            pairs={sprintPairs}
            boards={scope?.scrum ?? []}
            known={facets?.sprints ?? []}
            settings={settings}
            busy={loadingSprint}
            onChange={onSprint}
          />
        )}
      </FilterPopover>
      <ScopeChoices
        kind="repo"
        all="All repositories"
        options={repositories}
        selected={projectIds}
        disabled={disabled || !repositories.length}
        onChange={(ids) => onChange("projectIds", ids)}
      />
    </>
  );
}

function ScopeChoices({
  kind,
  all,
  options,
  selected,
  disabled,
  onChange,
}: {
  readonly kind: ScopeKind;
  readonly all: string;
  readonly options: readonly Choice[];
  readonly selected: Selection;
  readonly disabled: boolean;
  readonly onChange: (ids: Selection) => void;
}) {
  const { label, popupLabel } = scopeKinds[kind];
  const chosen = selected ?? options.map(({ id }) => id);
  const value =
    selected === null
      ? all
      : kind === "board" && selected.length === 1
        ? (options.find(({ id }) => id === selected[0])?.label ?? "1 selected")
        : `${selected.length} selected`;
  return (
    <FilterPopover
      label={label}
      value={value}
      triggerLabel={`${label}: ${value}`}
      popupLabel={popupLabel}
      popupClass="queue-scope-popup"
      disabled={disabled}
    >
      {() => (
        <>
          <div className="queue-scope-actions">
            <button type="button" className="quiet-button" onClick={() => onChange(null)}>
              Select all
            </button>
            <button type="button" className="quiet-button" onClick={() => onChange([])}>
              Clear
            </button>
          </div>
          {options.map(({ id, label }) => {
            const checked = chosen.includes(id);
            return (
              <label key={id} className="queue-scope-option">
                <input
                  type="checkbox"
                  checked={checked}
                  onChange={() => {
                    const next = checked ? chosen.filter((item) => item !== id) : [...chosen, id];
                    onChange(next.length === options.length ? null : next);
                  }}
                />
                {label}
              </label>
            );
          })}
        </>
      )}
    </FilterPopover>
  );
}
