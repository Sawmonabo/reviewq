/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor} from "./ids";

/**
 * Which copy of a delivered message the browser shows first.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DeliveredMessages".
 */
export type DeliveredMessages = "receipt_first" | "transcript_first";
/**
 * The ID a provider declares, unique across agents, Git hosts and issue trackers, such as
 * `gitlab`: 1 to 32 bytes of lowercase letters, digits and `-`.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProviderId".
 */
export type ProviderId = string;
/**
 * A form that can select an agent at first.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Preselect".
 */
export type Preselect = "launch" | "register";
/**
 * How a settings field is entered. The token is the `Password` field.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FieldInput".
 */
export type FieldInput = "url" | "email" | "password" | "choice";
/**
 * What the browser draws differently for an agent.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "AgentCapabilityInfo".
 */
export interface AgentCapabilityInfo {
  deliveredMessages: DeliveredMessages;
  /**
   * Whether ReviewQ can resume the agent's lost sessions.
   */
  recoversLostSession: boolean;
  [k: string]: unknown;
}
/**
 * One agent, as the browser draws and chooses it.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "AgentProviderInfo".
 */
export interface AgentProviderInfo {
  /**
   * What ReviewQ adds to the agent, such as `plugin`.
   */
  addOn: string;
  capabilities: AgentCapabilityInfo;
  /**
   * How a person types ReviewQ's command in the agent, such as `/reviewq`.
   */
  commandPrefix: string;
  id: ProviderId;
  mark: Mark;
  /**
   * The display name, such as `Claude Code`.
   */
  name: string;
  /**
   * The forms that select this agent at first.
   */
  preselectedFor: Preselect[];
  /**
   * The agent's place in a sentence that names every agent.
   */
  sentenceOrder: number;
  /**
   * The short name, such as `Claude`.
   */
  shortName: string;
  [k: string]: unknown;
}
/**
 * The agent's mark: one SVG path on a 24 by 24 box.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Mark".
 */
export interface Mark {
  path: string;
  roundCaps: boolean;
  strokeWidth: number;
  [k: string]: unknown;
}
/**
 * A label for one item and for several.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CountLabel".
 */
export interface CountLabel {
  many: string;
  one: string;
  [k: string]: unknown;
}
/**
 * One value a `choice` field offers, and its label.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "FieldChoice".
 */
export interface FieldChoice {
  label: string;
  value: string;
  [k: string]: unknown;
}
/**
 * One Git hosting service, as the browser draws its connection and its links.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "GitHostingProviderInfo".
 */
export interface GitHostingProviderInfo {
  /**
   * Added to a merge request's web address for its changes.
   */
  changesSuffix: string;
  /**
   * The connection's settings fields, in drawing order.
   */
  fields: SettingsFieldInfo[];
  id: ProviderId;
  /**
   * The logo, as SVG text.
   */
  logo: string;
  mergeRequestLink: LinkRule;
  name: string;
  profileLink: ProfileLink;
  /**
   * The status column of a report that the service's confirmations go in.
   */
  reportColumn: string;
  summary: string;
  updateLabel: CountLabel;
  [k: string]: unknown;
}
/**
 * One field of a connection's settings. The token is the `password` field; its value never
 * comes back from the service.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SettingsFieldInfo".
 */
export interface SettingsFieldInfo {
  /**
   * The values a `choice` field offers, in order.
   */
  choices: FieldChoice[];
  default: string | null;
  input: FieldInput;
  /**
   * The field's key in the connection's values, such as `origin`.
   */
  key: string;
  label: string;
  placeholder: string | null;
  [k: string]: unknown;
}
/**
 * What a merge request's web address looks like, as a person types one.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LinkRule".
 */
export interface LinkRule {
  /**
   * A pattern the address's path matches.
   */
  pathPattern: string;
  placeholder: string;
  schemes: string[];
  [k: string]: unknown;
}
/**
 * A user's profile path, with `{username}` in it, for a username that matches the pattern.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProfileLink".
 */
export interface ProfileLink {
  path: string;
  usernamePattern: string;
  [k: string]: unknown;
}
/**
 * One issue tracker, as the browser draws its connection.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "IssueTrackerProviderInfo".
 */
export interface IssueTrackerProviderInfo {
  /**
   * The connection's settings fields, in drawing order.
   */
  fields: SettingsFieldInfo[];
  id: ProviderId;
  /**
   * The logo, as SVG text.
   */
  logo: string;
  name: string;
  shortName: string;
  summary: string;
  [k: string]: unknown;
}
/**
 * The three lists, each in the order the build lists its providers.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProviderLists".
 */
export interface ProviderLists {
  agents: AgentProviderInfo[];
  gitHosting: GitHostingProviderInfo[];
  issueTrackers: IssueTrackerProviderInfo[];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProviderListsResponse".
 */
export interface ProviderListsResponse {
  cursor: EventCursor;
  data: ProviderLists;
  [k: string]: unknown;
}
