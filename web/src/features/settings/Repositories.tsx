import type { ProviderId } from "../../api/generated/ids";
import type {
  CatalogItem,
  SaveSettingsBoardScope,
  SaveSettingsRepositoryBinding,
  Skill,
} from "../../api/generated/settings";
import { providers } from "../../api/providers";
import { Icon } from "../../components/Icon";
import { CatalogDialog } from "./catalog/CatalogDialog";
import { repositoryName } from "./catalog/picker-items";
import { CheckoutSkill } from "./CheckoutSkill";
import { boardIncludesRepository, settingsFocus } from "./scope-draft";
import type { CatalogConnection } from "./scope-draft";

export function Repositories({
  boards,
  repositories,
  connection,
  connectionEpoch,
  disabled,
  browsing,
  onDismissCatalog,
  onAdd,
  onChange,
  onRemove,
  onMembership,
}: {
  readonly boards: readonly SaveSettingsBoardScope[];
  readonly repositories: readonly SaveSettingsRepositoryBinding[];
  readonly connection: CatalogConnection;
  readonly connectionEpoch: number;
  readonly disabled: boolean;
  readonly browsing: boolean;
  readonly onDismissCatalog: () => void;
  readonly onAdd: (items: readonly CatalogItem[]) => void;
  readonly onChange: (repo: SaveSettingsRepositoryBinding) => void;
  readonly onRemove: (id: string) => void;
  readonly onMembership: (scopeId: string, projectId: string, include: boolean) => void;
}) {
  const { agents, gitHosting, issueTracker } = providers();
  return (
    <section className="settings-section stack" aria-labelledby="settings-repositories">
      {browsing && (
        <CatalogDialog
          kind="projects"
          connection={connection}
          connectionEpoch={connectionEpoch}
          added={repositories.map((repo) => repo.projectId)}
          tracked={repositories.map((repo) => ({
            id: repo.projectId,
            label: repositoryName(repo.path),
            detail: repo.path,
            known: true,
          }))}
          onClose={onDismissCatalog}
          onAdd={onAdd}
        />
      )}
      <div className="settings-inline">
        <h3 id="settings-repositories">Tracked repositories</h3>
        <span className="meta">{repositories.length}</span>
      </div>
      {repositories.map((repo, index) => (
        <details className="settings-selection" key={repo.projectId} open={index === 0}>
          <summary id={`settings-repository-${repo.projectId}`}>
            <span className="settings-resource-icon">
              <Icon name="folder" />
            </span>
            <span className="settings-resource-name">
              <strong>{repo.path}</strong>
              <small>
                Project #{repo.projectId} · {repo.checkout || "Checkout unset"}
              </small>
            </span>
            <Icon name="chevronRight" size={14} />
          </summary>
          <fieldset className="settings-selection-body stack" disabled={disabled}>
            <label className="field">
              {`${issueTracker.shortName} boards`}
              <select
                aria-label={`${issueTracker.shortName} boards for ${repo.path}`}
                value={repo.boardSelection}
                onChange={(event) =>
                  onChange({
                    ...repo,
                    boardSelection: event.currentTarget.value === "any" ? "any" : "selected",
                  })
                }
              >
                <option value="selected">Selected boards</option>
                <option value="any">Any tracked board</option>
              </select>
            </label>
            {repo.boardSelection === "any" && (
              <p className="meta">
                Use tickets from any board you follow, including boards you add later.
              </p>
            )}
            {repo.boardSelection === "selected" && boards.length > 0 && (
              <fieldset className="settings-choice-group settings-choices">
                <legend>Included boards</legend>
                {boards.map((board) => (
                  <label key={board.scopeId} className="settings-check">
                    <input
                      type="checkbox"
                      checked={boardIncludesRepository(board, repo)}
                      onChange={(event) =>
                        onMembership(board.scopeId, repo.projectId, event.currentTarget.checked)
                      }
                    />
                    <span>
                      {board.name}
                      {!board.enabled && <small> · Paused</small>}
                    </span>
                  </label>
                ))}
              </fieldset>
            )}
            {!boards.some((board) => board.enabled && boardIncludesRepository(board, repo)) && (
              <p className="meta">
                {boards.length
                  ? "Select a team board to include this repository in your review queue."
                  : "Add a team board under Review scope to include this repository in your review queue."}
              </p>
            )}
            <label className="field">
              Local review checkout
              <input
                id={`checkout-${repo.projectId}`}
                value={repo.checkout ?? ""}
                placeholder="/home/you/repos/project"
                onChange={(event) =>
                  onChange({
                    ...repo,
                    checkout: event.currentTarget.value || null,
                    defaultSkills: {},
                  })
                }
              />
            </label>
            <div className="fields settings-default-skills">
              {agents.map((agent) => (
                <CheckoutSkill
                  key={JSON.stringify([
                    agent.id,
                    repo.projectId,
                    repo.checkout,
                    connection.values,
                    connection.expectedRevision,
                    connectionEpoch,
                  ])}
                  body={{
                    expectedRevision: connection.expectedRevision,
                    projectId: repo.projectId,
                    checkout: repo.checkout ?? "",
                    connection: { provider: connection.provider, values: connection.values },
                    token: connection.token,
                    agent: agent.id,
                  }}
                  agent={agent}
                  selected={repo.defaultSkills[agent.id] ?? null}
                  onSelect={(skill) =>
                    onChange({
                      ...repo,
                      defaultSkills: withDefaultSkill(repo.defaultSkills, agent.id, skill),
                    })
                  }
                />
              ))}
            </div>
            <button
              type="button"
              className="quiet-button settings-remove"
              onClick={() => {
                onRemove(repo.projectId);
                settingsFocus("settings-add-repository");
              }}
            >
              Remove repository
            </button>
          </fieldset>
        </details>
      ))}
      {!repositories.length && (
        <p className="meta">{`Add a ${gitHosting.name} project to configure its checkout.`}</p>
      )}
    </section>
  );
}

/**
 * The default skills with `agent`'s set to `skill`; without a skill the agent chooses at launch and
 * has no key. Keys stay in sorted order, as the reply gives them, so an undone choice leaves the
 * draft as saved.
 */
function withDefaultSkill(
  skills: SaveSettingsRepositoryBinding["defaultSkills"],
  agent: ProviderId,
  skill: Skill | null,
): SaveSettingsRepositoryBinding["defaultSkills"] {
  const kept = Object.entries(skills).filter(([key]) => key !== agent);
  const entries = skill ? [...kept, [agent, skill] as const] : kept;
  return Object.fromEntries(
    entries.sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0)),
  );
}
