/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {
  EventCursor,
  GitSha,
  ProviderId,
  ResourceId,
  ReviewId,
  Revision,
  RunId,
  SessionKey,
  SubmissionId
} from "./ids";
import type {ObservedInputDto} from "./sessions";
import type {Skill} from "./settings";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Invocation".
 */
export type Invocation =
  | {
      args: string | null;
      kind: "skill";
      name: string;
      path: string | null;
    }
  | {
      kind: "custom";
      prompt: string;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LaunchState".
 */
export type LaunchState = "queued" | "pending" | "confirmed" | "rejected" | "uncertain";
/**
 * What a launch in line waits out, as far as the step that failed tells.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Waiting".
 */
export type Waiting =
  | {
      kind: "provider";
      provider: ProviderId;
      [k: string]: unknown;
    }
  | {
      kind: "reviewq";
      [k: string]: unknown;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LaunchWaitMs".
 */
export type LaunchWaitMs = 86400000;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunPrepareRequestInvocation".
 */
export type RunPrepareRequestInvocation =
  | {
      args?: string | null;
      kind: "skill";
      name: string;
      path?: string | null;
    }
  | {
      kind: "custom";
      prompt: string;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunStartRequestInvocation".
 */
export type RunStartRequestInvocation =
  | {
      args?: string | null;
      kind: "skill";
      name: string;
      path?: string | null;
    }
  | {
      kind: "custom";
      prompt: string;
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "AvailableSkill".
 */
export interface AvailableSkill {
  description?: string | null;
  name: string;
  path: string;
  [k: string]: unknown;
}
/**
 * A launch withdrawn from the line before it started: it left the line and nothing of it
 * runs.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Cancelled".
 */
export interface Cancelled {
  reviewId: ReviewId;
  submissionId: SubmissionId;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Catalog".
 */
export interface Catalog {
  checkout: string;
  defaultSkill: Skill | null;
  models: Model[];
  provider: ProviderId;
  reviewId: ReviewId;
  settingsRevision: Revision;
  skills: AvailableSkill[];
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Model".
 */
export interface Model {
  defaultEffort: string | null;
  efforts: string[];
  id: string;
  isDefault: boolean;
  label: string;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LaunchCancelResponse".
 */
export interface LaunchCancelResponse {
  cursor: EventCursor;
  data: Cancelled;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LaunchReceiptResponse".
 */
export interface LaunchReceiptResponse {
  cursor: EventCursor;
  data: Receipt;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Receipt".
 */
export interface Receipt {
  agentJobId: ResourceId | null;
  agentSessionId: ResourceId | null;
  createdAt: Timestamp;
  observedInput: ObservedInputDto | null;
  reviewId: ReviewId;
  runId: RunId | null;
  sessionKey: SessionKey | null;
  state: LaunchState;
  submissionId: SubmissionId;
  updatedAt: Timestamp;
  /**
   * What a `Queued` launch waits out before it tries again, when a passing failure holds
   * it, its own or another launch's on the same agent host. Absent while it only waits for
   * a slot.
   */
  waiting?: Waiting | null;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Preview".
 */
export interface Preview {
  checkout: string;
  context: string | null;
  effort: string | null;
  invocation: Invocation;
  model: string | null;
  prompt: string;
  provider: ProviderId;
  reviewId: ReviewId;
  settingsRevision: Revision;
  sourceSha: GitSha;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunCatalogRequest".
 */
export interface RunCatalogRequest {
  provider: ProviderId;
  reviewId: ReviewId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunCatalogResponse".
 */
export interface RunCatalogResponse {
  cursor: EventCursor;
  data: Catalog;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunPrepareRequest".
 */
export interface RunPrepareRequest {
  context?: string | null;
  effort?: string | null;
  invocation?: RunPrepareRequestInvocation | null;
  model?: string | null;
  provider: ProviderId;
  reviewId: ReviewId;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunPreviewResponse".
 */
export interface RunPreviewResponse {
  cursor: EventCursor;
  data: Preview;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunStartRequest".
 */
export interface RunStartRequest {
  context?: string | null;
  effort?: string | null;
  expectedSettingsRevision: Revision;
  invocation: RunStartRequestInvocation;
  model?: string | null;
  provider: ProviderId;
  reviewId: ReviewId;
  sourceSha: GitSha;
  submissionId: SubmissionId;
}
