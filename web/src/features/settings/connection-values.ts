import type {
  GitHostingProviderInfo,
  IssueTrackerProviderInfo,
  SettingsFieldInfo,
} from "../../api/generated/providers";
import type {
  ConnectionDraft,
  Connections,
  Provider,
  SettingsDraft,
  TokenChanges,
  TokenInput,
} from "../../api/generated/settings";
import { connectionKey } from "../../api/providers";
import type { Providers } from "../../api/providers";

/** One Git hosting service or issue tracker, as its connection card draws it. */
export type ConnectionInfo = GitHostingProviderInfo | IssueTrackerProviderInfo;

/** A connection's values by declared field key; the token is never among them. */
type FieldValues = Readonly<Record<string, string | null | undefined>>;

/** The connections in drawing order: the Git hosting service first, then the issue tracker. */
export function connectionInfos({
  gitHosting,
  issueTracker,
}: Providers): readonly ConnectionInfo[] {
  return [gitHosting, issueTracker];
}

/** The listed connection whose ID is `provider`. */
export function connectionInfo(lists: Providers, provider: Provider): ConnectionInfo {
  return provider === connectionKey(lists.gitHosting) ? lists.gitHosting : lists.issueTracker;
}

/** The connection's address field: the first field entered as a URL. */
export function urlField(info: ConnectionInfo): SettingsFieldInfo | undefined {
  return info.fields.find((field) => field.input === "url");
}

/** The fields kept in the draft: every declared field but the token. */
export function draftFields(info: ConnectionInfo): readonly SettingsFieldInfo[] {
  return info.fields.filter((field) => field.input !== "password");
}

// Today's settings reply and draft hold each connection under its provider's ID, with the
// declared field keys as its properties.

/** The saved values of the connection `provider`. */
export function savedValues(connections: Connections, provider: Provider): FieldValues {
  return connections[provider] as unknown as FieldValues;
}

/** The draft values of the connection `provider`. */
export function draftValues(draft: SettingsDraft, provider: Provider): FieldValues {
  return draft[provider] as unknown as FieldValues;
}

/** The draft connection of `info` built from its saved values: a missing value takes the default. */
export function savedDraft(connections: Connections, info: ConnectionInfo): ConnectionDraft {
  const saved = savedValues(connections, connectionKey(info));
  return Object.fromEntries(
    draftFields(info).map((field) => [field.key, saved[field.key] ?? field.default ?? ""]),
  ) as unknown as ConnectionDraft;
}

/** Every connection's draft built from its saved values, in drawing order. */
export function savedDrafts(
  connections: Connections,
  lists: Providers,
): Pick<SettingsDraft, Provider> {
  return Object.fromEntries(
    connectionInfos(lists).map((info) => [connectionKey(info), savedDraft(connections, info)]),
  ) as unknown as Pick<SettingsDraft, Provider>;
}

/** What a save sends for each connection's token: a typed one replaces the saved one. */
export function tokenChanges(
  lists: Providers,
  tokens: Partial<Record<Provider, string>>,
): TokenChanges {
  return Object.fromEntries(
    connectionInfos(lists).map((info) => {
      const provider = connectionKey(info);
      return [provider, tokenInput(tokens[provider] ?? "")];
    }),
  ) as unknown as TokenChanges;
}

/** A typed token replaces the saved one; a blank field keeps it. */
export function tokenInput(value: string): TokenInput {
  return value ? { action: "replace", value } : { action: "keep" };
}

/** `draft` with the field `key` of the connection `provider` set to `value`. */
export function withField(
  draft: SettingsDraft,
  provider: Provider,
  key: string,
  value: string,
): SettingsDraft {
  return { ...draft, [provider]: { ...draftValues(draft, provider), [key]: value } };
}
