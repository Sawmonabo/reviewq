import type {
  GitHostingProviderInfo,
  IssueTrackerProviderInfo,
  SettingsFieldInfo,
} from "../../api/generated/providers";
import type { ProviderId } from "../../api/generated/ids";
import type {
  ConnectionDraft,
  ConnectionView,
  SaveSettings,
  SettingsDraft,
  TokenInput,
} from "../../api/generated/settings";
import type { Providers } from "../../api/providers";

/** One Git hosting service or issue tracker, as its connection card draws it. */
export type ConnectionInfo = GitHostingProviderInfo | IssueTrackerProviderInfo;

/** What a card reads from a saved connection. */
type SavedConnection = Pick<ConnectionView, "configured" | "identity" | "values">;

const NEVER_SAVED: SavedConnection = { configured: false, identity: null, values: {} };

/** The connections in drawing order: the Git hosting service first, then the issue tracker. */
export function connectionInfos({
  gitHosting,
  issueTracker,
}: Providers): readonly ConnectionInfo[] {
  return [gitHosting, issueTracker];
}

/** The listed connection whose ID is `provider`. */
export function connectionInfo(lists: Providers, provider: ProviderId): ConnectionInfo {
  return provider === lists.gitHosting.id ? lists.gitHosting : lists.issueTracker;
}

/** The connection's address field: the first field entered as a URL. */
export function urlField(info: ConnectionInfo): SettingsFieldInfo | undefined {
  return info.fields.find((field) => field.input === "url");
}

/** The fields kept in the draft: every declared field but the token. */
export function draftFields(info: ConnectionInfo): readonly SettingsFieldInfo[] {
  return info.fields.filter((field) => field.input !== "password");
}

/** The saved connection `provider`; one the reply does not hold reads as never saved. */
export function savedConnection(
  connections: readonly ConnectionView[],
  provider: ProviderId,
): SavedConnection {
  return connections.find((connection) => connection.provider === provider) ?? NEVER_SAVED;
}

/** The draft connection `provider`; one the draft does not hold has no values. */
export function draftConnection(draft: SettingsDraft, provider: ProviderId): ConnectionDraft {
  return (
    draft.connections.find((connection) => connection.provider === provider) ?? {
      provider,
      values: {},
    }
  );
}

/** The draft values of the connection `provider`, by declared field key. */
export function draftValues(draft: SettingsDraft, provider: ProviderId): ConnectionDraft["values"] {
  return draftConnection(draft, provider).values;
}

/** The draft connection of `info` built from its saved values: a missing value takes the default. */
export function savedDraft(
  connections: readonly ConnectionView[],
  info: ConnectionInfo,
): ConnectionDraft {
  const saved = savedConnection(connections, info.id).values;
  return {
    provider: info.id,
    values: Object.fromEntries(
      draftFields(info).map((field) => [field.key, saved[field.key] ?? field.default ?? ""]),
    ),
  };
}

/** Every connection's draft built from its saved values, in drawing order. */
export function savedDrafts(
  connections: readonly ConnectionView[],
  lists: Providers,
): ConnectionDraft[] {
  return connectionInfos(lists).map((info) => savedDraft(connections, info));
}

/** What a save sends for each connection's token: a typed one replaces the saved one. */
export function tokenChanges(
  lists: Providers,
  tokens: Partial<Record<ProviderId, string>>,
): SaveSettings["tokens"] {
  return Object.fromEntries(
    connectionInfos(lists).map((info) => [info.id, tokenInput(tokens[info.id] ?? "")]),
  );
}

/** A typed token replaces the saved one; a blank field keeps it. */
export function tokenInput(value: string): TokenInput {
  return value ? { action: "replace", value } : { action: "keep" };
}

/** `draft` with the connection of the same provider replaced by `connection`. */
export function withConnection(draft: SettingsDraft, connection: ConnectionDraft): SettingsDraft {
  return {
    ...draft,
    connections: draft.connections.map((known) =>
      known.provider === connection.provider ? connection : known,
    ),
  };
}

/** `draft` with the field `key` of the connection `provider` set to `value`. */
export function withField(
  draft: SettingsDraft,
  provider: ProviderId,
  key: string,
  value: string,
): SettingsDraft {
  return withConnection(draft, {
    provider,
    values: { ...draftValues(draft, provider), [key]: value },
  });
}
