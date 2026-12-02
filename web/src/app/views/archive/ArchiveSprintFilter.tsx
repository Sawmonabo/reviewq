import { useState } from "react";
import { Icon } from "../../../components/Icon";
import { FilterPopover } from "../FilterPopover";
import { SprintBoardGroup } from "../queue-scope/SprintBoardGroup";

type Sprint = { readonly id: string; readonly label: string; readonly board: string };

export function ArchiveSprintFilter({
  options,
  selected,
  pending,
  onChange,
}: {
  readonly options: readonly Sprint[];
  readonly selected: readonly string[];
  readonly pending: boolean;
  readonly onChange: (next: readonly string[]) => void;
}) {
  const label =
    selected.length === 1
      ? (options.find((option) => option.id === selected[0])?.label ?? "1 selected")
      : selected.length
        ? `${selected.length} selected`
        : "Any sprint";
  return (
    <FilterPopover
      label="Sprint"
      value={label}
      triggerLabel="Filter by sprint"
      popupLabel="Choose sprints"
      popupClass="archive-sprint-popover"
      icon={<Icon name="refresh" size={15} />}
    >
      {(close) => (
        <ArchiveSprintChoices
          options={options}
          selected={selected}
          pending={pending}
          onChange={onChange}
          close={close}
        />
      )}
    </FilterPopover>
  );
}

function ArchiveSprintChoices({
  options,
  selected,
  pending,
  onChange,
  close,
}: {
  readonly options: readonly Sprint[];
  readonly selected: readonly string[];
  readonly pending: boolean;
  readonly onChange: (next: readonly string[]) => void;
  readonly close: () => void;
}) {
  const [search, setSearch] = useState("");
  const query = search.trim().toLocaleLowerCase();
  const matching = options.filter((sprint) =>
    searchKey(sprint).toLocaleLowerCase().includes(query),
  );
  const boards = new Map<string, Sprint[]>();
  for (const sprint of matching) {
    const entries = boards.get(sprint.board) ?? [];
    entries.push(sprint);
    boards.set(sprint.board, entries);
  }
  return (
    <>
      <label className="archive-sprint-search">
        <Icon name="search" size={14} />
        <input
          aria-label="Find a sprint"
          placeholder="Find a sprint…"
          maxLength={200}
          value={search}
          autoFocus
          onChange={(event) => setSearch(event.currentTarget.value)}
        />
      </label>
      <button
        type="button"
        className="archive-sprint-any"
        aria-pressed={!selected.length}
        onClick={() => onChange([])}
      >
        Any sprint
        {!selected.length && <Icon name="check" size={13} />}
      </button>
      {[...boards].map(([board, sprints]) => (
        <SprintBoardGroup
          key={board}
          name={board}
          className="archive-sprint-board"
          optionClassName="archive-sprint-option"
          choices={sprints}
          query={query}
          searchKey={searchKey}
          selected={selected}
          keyOf={(sprint) => sprint.id}
          cap={32}
          render={(sprint) => sprint.label}
          onChange={onChange}
        />
      ))}
      {!matching.length && (
        <p className="archive-sprint-empty">
          {pending
            ? "Loading sprints…"
            : search
              ? "No sprints match your search"
              : "No qualified sprints found"}
        </p>
      )}
      <div className="archive-popup-footer">
        <span>{selected.length ? `${selected.length} selected` : "Select one or more"}</span>
        <button className="quiet-button" type="button" onClick={close}>
          Done
        </button>
      </div>
    </>
  );
}

function searchKey({ label, board }: Sprint) {
  return `${label} ${board}`;
}
