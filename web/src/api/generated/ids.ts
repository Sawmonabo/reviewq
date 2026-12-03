/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

/**
 * The ID a provider declares, unique across agents, Git hosts and issue trackers: 1 to 32
 * bytes of lowercase letters, digits and `-`.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProviderId".
 */
export type ProviderId = string;
/**
 * A user of the Git host.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "UserId".
 */
export type UserId = string;
/**
 * A nonnegative, exactly representable JSON count or byte offset.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SafeCount".
 */
export type SafeCount = number;
/**
 * One opaque, path-safe ReviewQ review ID.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewId".
 */
export type ReviewId = string;
/**
 * A full SHA-1 or SHA-256 Git object name.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "GitSha".
 */
export type GitSha = string;
/**
 * A durable event cursor serialized as a canonical decimal string.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "EventCursor".
 */
export type EventCursor = string;
/**
 * A board of the issue tracker.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "BoardId".
 */
export type BoardId = string;
/**
 * The verified session key within a run.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SessionKey".
 */
export type SessionKey = string;
/**
 * A registered run identifier.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "RunId".
 */
export type RunId = string;
/**
 * A positive merge request IID within its project on the Git host.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "MergeRequestIid".
 */
export type MergeRequestIid = string;
/**
 * A positive project identity on the Git host.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ProjectId".
 */
export type ProjectId = string;
/**
 * A sprint of an issue tracker board.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SprintId".
 */
export type SprintId = string;
/**
 * An issue key of the issue tracker.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TicketKey".
 */
export type TicketKey = string;
/**
 * An opaque keyset continuation for list resources.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "PageCursor".
 */
export type PageCursor = string;
/**
 * The public ID carried by a resource invalidation, interpreted by its kind.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ResourceId".
 */
export type ResourceId = string;
/**
 * A logical settings or decision revision.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Revision".
 */
export type Revision = string;
/**
 * The client-provided stable retry key.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SubmissionId".
 */
export type SubmissionId = string;
/**
 * An agent's turn in a scoped source.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TurnId".
 */
export type TurnId = string;
/**
 * A signed handle for a displayed review checkpoint.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CheckpointId".
 */
export type CheckpointId = string;
/**
 * A visible source entry's identity.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptItemId".
 */
export type TranscriptItemId = string;
/**
 * SHA-256 of exact report bytes.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReportHash".
 */
export type ReportHash = string;
/**
 * A durable event cursor serialized as a canonical decimal string.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "EventReplayCursor".
 */
export type EventReplayCursor = string;
/**
 * A note ID on a merge request.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NoteId".
 */
export type NoteId = string;
/**
 * An opaque continuation for one bounded history source.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptCursor".
 */
export type TranscriptCursor = string;
/**
 * A generation independent of the global event journal.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TranscriptGeneration".
 */
export type TranscriptGeneration = string;
