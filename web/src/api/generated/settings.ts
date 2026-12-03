/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, PageCursor, ProjectId, ProviderId, ResourceId, Revision} from "./ids";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "BoardType".
 */
export type BoardType = "scrum" | "kanban";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "BoardSelection".
 */
export type BoardSelection = "selected" | "any";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CatalogKind".
 */
export type CatalogKind =
  "projects" | "reviewers" | "reviewerSuggestions" | "boards" | "board" | "statuses" | "filters" | "sprints";
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[a-z0-9-]{1,32}$".
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TokenInput".
 */
export type TokenInput =
  | {
      action: "keep";
    }
  | {
      action: "replace";
      value: string;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProjectView".
 */
export type ProjectView = "member" | "starred" | "all";
/**
 * The kind of service a connection reaches; settings keep one connection of each.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ConnectionKind".
 */
export type ConnectionKind = "git_hosting" | "issue_tracker";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ConnectionsState".
 */
export type ConnectionsState = "setup" | "connected" | "disconnected";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "BoardScope".
 */
export interface BoardScope {
  boardId: ResourceId;
  enabled: boolean;
  name: string;
  projectIds: ProjectId[];
  reviewStatusIds: ResourceId[];
  scopeId: ResourceId;
  storyPointsField: string | null;
  teamFilterId: ResourceId | null;
  ticketProjectKeys: string[];
  type: BoardType;
}
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[a-z0-9-]{1,32}$".
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^[a-z0-9-]{1,32}$".
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Skill".
 */
export interface Skill {
  name: string;
  path: string;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CatalogItem".
 */
export interface CatalogItem {
  boardId: ResourceId | null;
  boardType: BoardType | null;
  estimateField: string | null;
  id: ResourceId;
  label: string;
  outsideView?: boolean | null;
  path: string | null;
  reviewer?: CatalogReviewer | null;
  state: string | null;
  statusIds: ResourceId[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CatalogReviewer".
 */
export interface CatalogReviewer {
  publicEmail: string | null;
  username: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CatalogRequest".
 */
export interface CatalogRequest {
  boardId?: ResourceId | null;
  cursor?: PageCursor | null;
  expectedRevision: Revision;
  kind: CatalogKind;
  provider: ProviderId;
  q?: string | null;
  states?: string[];
  token: TokenInput;
  values: {
    [k: string]: string;
  };
  view?: ProjectView | null;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CatalogResponse".
 */
export interface CatalogResponse {
  cursor: EventCursor;
  data: CatalogResult;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CatalogResult".
 */
export interface CatalogResult {
  items: CatalogItem[];
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CheckoutSkills".
 */
export interface CheckoutSkills {
  checkout: string;
  projectId: ProjectId;
  provider: ProviderId;
  settingsRevision: Revision;
  skills: Skill[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CheckoutSkillsRequest".
 */
export interface CheckoutSkillsRequest {
  agent: ProviderId;
  checkout: string;
  connection: ConnectionDraft;
  expectedRevision: Revision;
  projectId: ProjectId;
  token: TokenInput;
}
/**
 * A drafted connection: its provider, and the value of each field the provider declares, by
 * the field's key, without the secret field.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ConnectionDraft".
 */
export interface ConnectionDraft {
  provider: ProviderId;
  values: {
    [k: string]: string;
  };
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CheckoutSkillsResponse".
 */
export interface CheckoutSkillsResponse {
  cursor: EventCursor;
  data: CheckoutSkills;
  [k: string]: unknown;
}
/**
 * A connection as saved: its provider and kind, and the value of each field the provider
 * declares, by the field's key, without the secret field. A kind with nothing saved names the
 * provider of that kind and has no values.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ConnectionView".
 */
export interface ConnectionView {
  configured: boolean;
  identity: Identity | null;
  kind: ConnectionKind;
  provider: ProviderId;
  values: {
    [k: string]: string;
  };
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Identity".
 */
export interface Identity {
  id: ResourceId;
  label: string;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisconnectSettings".
 */
export interface DisconnectSettings {
  expectedRevision: Revision;
  provider: ProviderId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RepositoryBinding".
 */
export interface RepositoryBinding {
  boardSelection: BoardSelection;
  checkout: string | null;
  /**
   * The skill each agent's launches start with; an agent without a key chooses at launch.
   */
  defaultSkills: {
    [k: string]: Skill;
  };
  path: string;
  projectId: ProjectId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveSettings".
 */
export interface SaveSettings {
  draft: SettingsDraft;
  expectedRevision: Revision;
  /**
   * Each drafted connection's token, by its provider.
   */
  tokens: {
    [k: string]: TokenInput;
  };
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SettingsDraft".
 */
export interface SettingsDraft {
  additionalReviewerIds: ResourceId[];
  boards: SaveSettingsBoardScope[];
  /**
   * One connection of each kind.
   */
  connections: ConnectionDraft[];
  repositories: SaveSettingsRepositoryBinding[];
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveSettingsBoardScope".
 */
export interface SaveSettingsBoardScope {
  boardId: ResourceId;
  enabled: boolean;
  name: string;
  projectIds: ProjectId[];
  reviewStatusIds: ResourceId[];
  scopeId: ResourceId;
  storyPointsField?: string | null;
  teamFilterId?: ResourceId | null;
  ticketProjectKeys: string[];
  type: BoardType;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveSettingsRepositoryBinding".
 */
export interface SaveSettingsRepositoryBinding {
  boardSelection: BoardSelection;
  checkout?: string | null;
  /**
   * The skill each agent's launches start with; an agent without a key chooses at launch.
   */
  defaultSkills: {
    [k: string]: Skill;
  };
  path: string;
  projectId: ProjectId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SettingsResponse".
 */
export interface SettingsResponse {
  cursor: EventCursor;
  data: SettingsView;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SettingsView".
 */
export interface SettingsView {
  additionalReviewerIds: ResourceId[];
  boards: BoardScope[];
  /**
   * One connection of each kind, in kind order.
   */
  connections: ConnectionView[];
  mode: ConnectionsState;
  repositories: RepositoryBinding[];
  settingsRevision: Revision;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TestConnection".
 */
export interface TestConnection {
  expectedRevision: Revision;
  provider: ProviderId;
  token: TokenInput;
  values: {
    [k: string]: string;
  };
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "VerifiedConnection".
 */
export interface VerifiedConnection {
  identity: Identity;
  provider: ProviderId;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "VerifiedConnectionResponse".
 */
export interface VerifiedConnectionResponse {
  cursor: EventCursor;
  data: VerifiedConnection;
  [k: string]: unknown;
}
