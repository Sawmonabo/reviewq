import type { SettingsFieldInfo } from "../../api/generated/providers";
import type { ProviderId } from "../../api/generated/ids";
import type { Identity, SettingsDraft, SettingsView } from "../../api/generated/settings";
import { providers } from "../../api/providers";
import { Notice } from "../../components/Notice";
import { connectionInfos, draftFields, draftValues, savedConnection } from "./connection-values";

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

/** One card per listed connection, each drawing its declared fields in their declared order. */
export function ConnectionsPage({
  snapshot,
  draft,
  tokens,
  testing,
  verified,
  errors,
  busy,
  onField,
  onToken,
  onCheck,
  onDisconnect,
}: {
  readonly snapshot: SettingsView;
  readonly draft: SettingsDraft;
  readonly tokens: Partial<Record<ProviderId, string>>;
  readonly testing: ProviderId | undefined;
  readonly verified: Partial<Record<ProviderId, Identity>>;
  readonly errors: Partial<Record<ProviderId, string>>;
  readonly busy: boolean;
  readonly onField: (provider: ProviderId, key: string, value: string) => void;
  readonly onToken: (provider: ProviderId, token: string) => void;
  readonly onCheck: (provider: ProviderId) => void;
  readonly onDisconnect: (provider: ProviderId) => void;
}) {
  const lists = providers();
  return (
    <div className="settings-connection-grid">
      {connectionInfos(lists).map((info) => {
        const provider = info.id;
        // An issue tracker is tested by its short name; a Git hosting service has only its name.
        const testName = info === lists.issueTracker ? lists.issueTracker.shortName : info.name;
        const connection = savedConnection(snapshot.connections, provider);
        const saved = connection.values;
        const values = draftValues(draft, provider);
        const changed =
          Boolean(tokens[provider]) ||
          draftFields(info).some(
            (field) => values[field.key] !== (saved[field.key] ?? field.default ?? ""),
          );
        const state = cardState(verified[provider]?.label, changed, connection);
        const field = (declared: SettingsFieldInfo) => {
          switch (declared.input) {
            case "password":
              return (
                <label className="field" key={declared.key}>
                  {declared.label}
                  <input
                    type="password"
                    value={tokens[provider] ?? ""}
                    autoComplete="new-password"
                    spellCheck={false}
                    onChange={(event) => onToken(provider, event.currentTarget.value)}
                    placeholder={
                      connection.configured ? "Saved token · leave blank to keep" : undefined
                    }
                  />
                </label>
              );
            case "choice":
              return (
                <label className="field" key={declared.key}>
                  {declared.label}
                  <select
                    value={values[declared.key] ?? declared.default ?? ""}
                    onChange={(event) => onField(provider, declared.key, event.currentTarget.value)}
                  >
                    {declared.choices.map((choice) => (
                      <option key={choice.value} value={choice.value}>
                        {choice.label}
                      </option>
                    ))}
                  </select>
                </label>
              );
            default:
              return (
                <label className="field" key={declared.key}>
                  {declared.label}
                  <input
                    type={declared.input}
                    value={values[declared.key] ?? ""}
                    onChange={(event) => onField(provider, declared.key, event.currentTarget.value)}
                    placeholder={declared.placeholder ?? undefined}
                  />
                </label>
              );
          }
        };
        return (
          <fieldset className="settings-connection-card" key={info.id} disabled={busy}>
            <legend className="sr-only">{info.name}</legend>
            <div className="settings-connection-heading">
              <img
                src={`data:image/svg+xml,${encodeURIComponent(info.logo)}`}
                alt=""
                width={27}
                height={27}
              />
              <div>
                <h3>{info.name}</h3>
                <p className="meta">{info.summary}</p>
              </div>
              <span
                className="settings-state"
                data-active={state.kind === "verified" || state.kind === "configured" || undefined}
              >
                {badges[state.kind]}
              </span>
            </div>
            <div className="settings-fields">{info.fields.map(field)}</div>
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
                  aria-label={`Test ${testName}`}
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
