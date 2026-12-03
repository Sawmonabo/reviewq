/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, PageCursor, ProjectId, ResourceId, Revision} from "./ids";
import type {HostProviderDto} from "./sessions";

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
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ConnectionDraft".
 */
export type ConnectionDraft = GitlabDraft | JiraDraft;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TokenType".
 */
export type TokenType = "scoped" | "unscoped";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Provider".
 */
export type Provider = "gitlab" | "jira";
/**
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
  jiraProjectKeys: string[];
  name: string;
  projectIds: ProjectId[];
  reviewStatusIds: ResourceId[];
  scopeId: ResourceId;
  storyPointsField: string | null;
  teamFilterId: ResourceId | null;
  type: BoardType;
}
/**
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
  connection: ConnectionDraft;
  cursor?: PageCursor | null;
  expectedRevision: Revision;
  kind: CatalogKind;
  provider: Provider;
  q?: string | null;
  states?: string[];
  token: TokenInput;
  view?: ProjectView | null;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "GitlabDraft".
 */
export interface GitlabDraft {
  origin: string;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "JiraDraft".
 */
export interface JiraDraft {
  email: string;
  site: string;
  tokenType: TokenType;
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
  provider: HostProviderDto;
  settingsRevision: Revision;
  skills: Skill[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CheckoutSkillsRequest".
 */
export interface CheckoutSkillsRequest {
  checkout: string;
  expectedRevision: Revision;
  gitlab: GitlabDraft;
  projectId: ProjectId;
  provider: HostProviderDto;
  token: TokenInput;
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
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Connections".
 */
export interface Connections {
  gitlab: GitlabConnection;
  jira: JiraConnection;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "GitlabConnection".
 */
export interface GitlabConnection {
  configured: boolean;
  identity: Identity | null;
  origin: string | null;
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
 * via the `definition` "JiraConnection".
 */
export interface JiraConnection {
  configured: boolean;
  email: string | null;
  identity: Identity | null;
  site: string | null;
  tokenType: TokenType | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DefaultSkills".
 */
export interface DefaultSkills {
  claude: Skill | null;
  codex: Skill | null;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DisconnectSettings".
 */
export interface DisconnectSettings {
  expectedRevision: Revision;
  provider: Provider;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RepositoryBinding".
 */
export interface RepositoryBinding {
  boardSelection: BoardSelection;
  checkout: string | null;
  defaultSkills: DefaultSkills;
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
  tokens: TokenChanges;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SettingsDraft".
 */
export interface SettingsDraft {
  additionalReviewerIds: ResourceId[];
  boards: SaveSettingsBoardScope[];
  gitlab: GitlabDraft;
  jira: JiraDraft;
  repositories: SaveSettingsRepositoryBinding[];
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveSettingsBoardScope".
 */
export interface SaveSettingsBoardScope {
  boardId: ResourceId;
  enabled: boolean;
  jiraProjectKeys: string[];
  name: string;
  projectIds: ProjectId[];
  reviewStatusIds: ResourceId[];
  scopeId: ResourceId;
  storyPointsField?: string | null;
  teamFilterId?: ResourceId | null;
  type: BoardType;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveSettingsRepositoryBinding".
 */
export interface SaveSettingsRepositoryBinding {
  boardSelection: BoardSelection;
  checkout?: string | null;
  defaultSkills: SaveSettingsDefaultSkills;
  path: string;
  projectId: ProjectId;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SaveSettingsDefaultSkills".
 */
export interface SaveSettingsDefaultSkills {
  claude?: Skill | null;
  codex?: Skill | null;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TokenChanges".
 */
export interface TokenChanges {
  gitlab: TokenInput;
  jira: TokenInput;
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
  connections: Connections;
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
  connection: ConnectionDraft;
  expectedRevision: Revision;
  provider: Provider;
  token: TokenInput;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "VerifiedConnection".
 */
export interface VerifiedConnection {
  identity: Identity;
  provider: Provider;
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
