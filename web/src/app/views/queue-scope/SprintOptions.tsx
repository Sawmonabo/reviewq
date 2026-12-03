import { useEffect, useRef, useState } from "react";
import { providers } from "../../../api/providers";
import { browseCatalog } from "../../../api/settings";
import type { SprintFacet } from "../../../api/generated/queue";
import type { BoardScope, SettingsView } from "../../../api/generated/settings";
import { describeError } from "../../../lib/presentation";
import { sprintModes, sprintPairKey } from "./filters";
import type { SprintMode } from "./filters";
import { SprintBoardGroup } from "./SprintBoardGroup";

type SprintChoice = { readonly id: string; readonly label: string; readonly state: string | null };
type EarlierPage = { readonly choices: readonly SprintChoice[]; readonly next: string | null };
/** One load of earlier sprints at a time, for the whole picker; a failure shows under all boards. */
type EarlierSprintsState =
  | { readonly kind: "idle" }
  | { readonly kind: "loading"; readonly boardId: string }
  | { readonly kind: "failed"; readonly error: string };

export function SprintOptions({
  mode,
  pairs,
  boards,
  known,
  settings,
  busy,
  onChange,
}: {
  readonly mode: SprintMode;
  readonly pairs: readonly string[];
  readonly boards: readonly BoardScope[];
  readonly known: readonly SprintFacet[];
  readonly settings: SettingsView | undefined;
  readonly busy: boolean;
  readonly onChange: (mode: SprintMode, pairs: readonly string[]) => void;
}) {
  const [search, setSearch] = useState("");
  const [earlier, setEarlier] = useState<Readonly<Record<string, EarlierPage>>>({});
  const [load, setLoad] = useState<EarlierSprintsState>({ kind: "idle" });
  const request = useRef<AbortController | undefined>(undefined);
  useEffect(() => () => request.current?.abort(), []);
  const { issueTracker } = providers();
  const tracker = settings?.connections.find(
    (connection) => connection.provider === issueTracker.id,
  );
  const query = search.trim().toLocaleLowerCase();

  async function browse(boardId: string) {
    if (
      !settings ||
      !tracker ||
      issueTracker.fields.some(
        (field) => field.input !== "password" && !tracker.values[field.key],
      ) ||
      load.kind === "loading"
    )
      return;
    const controller = new AbortController();
    request.current = controller;
    setLoad({ kind: "loading", boardId });
    try {
      const page = earlier[boardId];
      const { data } = await browseCatalog(
        {
          kind: "sprints",
          provider: tracker.provider,
          boardId,
          expectedRevision: settings.settingsRevision,
          values: tracker.values,
          states: ["closed"],
          token: { action: "keep" },
          cursor: page?.next ?? null,
        },
        controller.signal,
      );
      if (controller.signal.aborted) return;
      const choices = new Map(
        (page?.choices ?? [])
          .filter(({ id }) => pairs.includes(sprintPairKey(boardId, id)))
          .map((choice) => [choice.id, choice]),
      );
      for (const { id, label, state } of data.items.filter((item) => item.boardId === boardId)) {
        choices.set(id, { id, label, state });
      }
      setEarlier({
        ...earlier,
        [boardId]: { choices: [...choices.values()], next: data.nextCursor },
      });
      setLoad({ kind: "idle" });
    } catch (error) {
      if (!controller.signal.aborted) setLoad({ kind: "failed", error: describeError(error) });
    }
  }

  return (
    <>
      <fieldset className="queue-scope-group" aria-label="Sprint mode">
        {(Object.keys(sprintModes) as (keyof typeof sprintModes)[]).map((id) => (
          <label className="queue-scope-option" key={id}>
            <input
              type="radio"
              name="queue-sprint-mode"
              checked={mode === id}
              disabled={busy}
              onChange={() => onChange(id, [])}
            />
            {sprintModes[id]}
          </label>
        ))}
      </fieldset>
      <input
        aria-label="Search sprints"
        placeholder="Find a sprint…"
        maxLength={200}
        value={search}
        onChange={(event) => setSearch(event.currentTarget.value)}
      />
      {mode === "selected" && (
        <div className="queue-sprint-selected" aria-label="Selected sprints">
          {pairs.map((key) => {
            const [boardId, sprintId] = key.split(":");
            const label =
              known.find((entry) => entry.boardId === boardId && entry.id === sprintId)?.label ??
              earlier[boardId ?? ""]?.choices.find((entry) => entry.id === sprintId)?.label ??
              `Sprint ${sprintId ?? ""}`;
            const board = boards.find((entry) => entry.boardId === boardId)?.name;
            return (
              <button
                key={key}
                type="button"
                aria-label={`Remove ${label}${board ? ` from ${board}` : ""}`}
                className="quiet-button"
                disabled={busy}
                onClick={() => {
                  const next = pairs.filter((item) => item !== key);
                  onChange(next.length ? "selected" : "active", next);
                }}
              >
                {label} ×
              </button>
            );
          })}
        </div>
      )}
      {boards.map((board) => {
        const page = earlier[board.boardId];
        const items = new Map((page?.choices ?? []).map((choice) => [choice.id, choice]));
        for (const { id, label } of known.filter((choice) => choice.boardId === board.boardId)) {
          if (!items.has(id)) items.set(id, { id, label, state: null });
        }
        return (
          <SprintBoardGroup
            key={board.boardId}
            name={board.name}
            className="queue-scope-group"
            optionClassName="queue-scope-option"
            choices={[...items.values()]}
            query={query}
            searchKey={({ label }) => label}
            compare={(left, right) =>
              left.label.localeCompare(right.label, undefined, { numeric: true })
            }
            selected={pairs}
            shown={mode === "selected"}
            keyOf={(choice) => sprintPairKey(board.boardId, choice.id)}
            cap={32}
            busy={busy}
            noMatch={<p className="queue-scope-no-results">No loaded sprints match</p>}
            render={(choice) => (
              <span>
                {choice.label}
                {choice.state && <small>{choice.state}</small>}
              </span>
            )}
            onChange={(next) => onChange(next.length ? "selected" : "active", next)}
          >
            {page?.next !== null && tracker?.configured && (
              <button
                className="quiet-button"
                type="button"
                disabled={load.kind === "loading"}
                onClick={() => void browse(board.boardId)}
              >
                {load.kind === "loading" && load.boardId === board.boardId
                  ? "Loading…"
                  : page
                    ? "More earlier sprints"
                    : "Browse earlier sprints"}
              </button>
            )}
          </SprintBoardGroup>
        );
      })}
      {load.kind === "failed" && (
        <p className="queue-scope-error" role="alert">
          {load.error}
        </p>
      )}
    </>
  );
}
