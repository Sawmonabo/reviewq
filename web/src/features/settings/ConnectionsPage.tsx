import type { Identity, Provider, SettingsDraft, SettingsView } from "../../api/generated/settings";
import { Notice } from "../../components/Notice";
import gitlabLogo from "./gitlab.svg";
import jiraLogo from "./jira.svg";

// One card's condition. The badge reads the kind; the line under it reads the account when known.
type ConnectionCardState =
  | { readonly kind: "verified"; readonly label: string }
  | { readonly kind: "edited" }
  | { readonly kind: "configured"; readonly identity?: Identity | undefined }
  | { readonly kind: "disconnected"; readonly identity?: Identity | undefined };

const badges: Record<ConnectionCardState["kind"], string> = {
  verified: "Test passed",
  edited: "Draft settings",
  configured: "Configured",
  disconnected: "Disconnected",
};

export function ConnectionsPage({
  snapshot,
  draft,
  tokens,
  testing,
  verified,
  errors,
  busy,
  onConnection,
  onToken,
  onCheck,
  onDisconnect,
}: {
  readonly snapshot: SettingsView;
  readonly draft: SettingsDraft;
  readonly tokens: Record<Provider, string>;
  readonly testing: Provider | undefined;
  readonly verified: Partial<Record<Provider, Identity>>;
  readonly errors: Partial<Record<Provider, string>>;
  readonly busy: boolean;
  readonly onConnection: <P extends Provider>(provider: P, values: SettingsDraft[P]) => void;
  readonly onToken: (provider: Provider, token: string) => void;
  readonly onCheck: (provider: Provider) => void;
  readonly onDisconnect: (provider: Provider) => void;
}) {
  return (
    <div className="settings-connection-grid">
      {(["gitlab", "jira"] as const).map((provider) => {
        const isGitLab = provider === "gitlab";
        const connection = snapshot.connections[provider];
        const changed =
          Boolean(tokens[provider]) ||
          (isGitLab
            ? draft.gitlab.origin !== (snapshot.connections.gitlab.origin ?? "")
            : draft.jira.site !== (snapshot.connections.jira.site ?? "") ||
              draft.jira.email !== (snapshot.connections.jira.email ?? "") ||
              draft.jira.tokenType !== (snapshot.connections.jira.tokenType ?? "unscoped"));
        const state = cardState(verified[provider]?.label, changed, connection);
        const token = (
          <label className="field">
            {isGitLab ? "Personal access token" : "API token"}
            <input
              type="password"
              value={tokens[provider]}
              autoComplete="new-password"
              spellCheck={false}
              onChange={(event) => onToken(provider, event.currentTarget.value)}
              placeholder={connection.configured ? "Saved token · leave blank to keep" : undefined}
            />
          </label>
        );
        return (
          <fieldset className="settings-connection-card" key={provider} disabled={busy}>
            <legend className="sr-only">{isGitLab ? "GitLab" : "Jira Cloud"}</legend>
            <div className="settings-connection-heading">
              <img src={isGitLab ? gitlabLogo : jiraLogo} alt="" width={27} height={27} />
              <div>
                <h3>{isGitLab ? "GitLab" : "Jira Cloud"}</h3>
                <p className="meta">
                  {isGitLab
                    ? "Merge requests, repository scope and review discussions"
                    : "Project boards, review statuses and ticket details"}
                </p>
              </div>
              <span
                className="settings-state"
                data-active={state.kind === "verified" || state.kind === "configured" || undefined}
              >
                {badges[state.kind]}
              </span>
            </div>
            <div className="settings-fields">
              {isGitLab ? (
                <>
                  <label className="field">
                    GitLab address
                    <input
                      type="url"
                      value={draft.gitlab.origin}
                      onChange={(event) =>
                        onConnection("gitlab", { origin: event.currentTarget.value })
                      }
                      placeholder="https://gitlab.example.com"
                    />
                  </label>
                  {token}
                </>
              ) : (
                <>
                  <label className="field">
                    Jira site
                    <input
                      type="url"
                      value={draft.jira.site}
                      onChange={(event) =>
                        onConnection("jira", { ...draft.jira, site: event.currentTarget.value })
                      }
                      placeholder="https://team.atlassian.net"
                    />
                  </label>
                  <label className="field">
                    Account email
                    <input
                      type="email"
                      value={draft.jira.email}
                      onChange={(event) =>
                        onConnection("jira", { ...draft.jira, email: event.currentTarget.value })
                      }
                    />
                  </label>
                  {token}
                  <label className="field">
                    Token type
                    <select
                      value={draft.jira.tokenType}
                      onChange={(event) =>
                        onConnection("jira", {
                          ...draft.jira,
                          tokenType: event.currentTarget.value === "scoped" ? "scoped" : "unscoped",
                        })
                      }
                    >
                      <option value="unscoped">Unscoped</option>
                      <option value="scoped">Scoped</option>
                    </select>
                  </label>
                </>
              )}
            </div>
            {errors[provider] && <Notice>{errors[provider]}</Notice>}
            <div className="settings-connection-footer">
              <p
                className={state.kind === "verified" ? "connection-verified meta" : "meta"}
                role="status"
              >
                {footerLine(state)}
              </p>
              <div className="actions">
                {connection.configured && (
                  <button
                    type="button"
                    className="quiet-button"
                    onClick={() => onDisconnect(provider)}
                  >
                    Disconnect
                  </button>
                )}
                <button
                  type="button"
                  disabled={Boolean(testing)}
                  aria-label={isGitLab ? "Test GitLab" : "Test Jira"}
                  onClick={() => onCheck(provider)}
                >
                  {testing === provider ? "Checking…" : "Test connection"}
                </button>
              </div>
            </div>
          </fieldset>
        );
      })}
    </div>
  );
}

function cardState(
  label: string | undefined,
  changed: boolean,
  connection: { readonly configured: boolean; readonly identity: Identity | null },
): ConnectionCardState {
  if (label) return { kind: "verified", label };
  if (changed) return { kind: "edited" };
  const identity = connection.identity ?? undefined;
  return connection.configured
    ? { kind: "configured", identity }
    : { kind: "disconnected", identity };
}

// A saved connection without an account leaves the line empty rather than asking to connect.
function footerLine(state: ConnectionCardState) {
  switch (state.kind) {
    case "verified":
      return `Connected as ${state.label}`;
    case "edited":
      return "Test the connection to check these edits.";
    case "configured":
    case "disconnected":
      if (state.identity) return `Account · ${state.identity.label}`;
      return state.kind === "configured" ? "" : "Enter an address and token to connect.";
  }
}
