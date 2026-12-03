/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, PageCursor, SafeCount, TicketKey} from "./ids";
import type {Timestamp} from "./timestamp";

/**
 * A comment on an issue of the issue tracker.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "CommentId".
 */
export type CommentId = string;
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TicketComment".
 */
export interface TicketComment {
  author: string | null;
  authorId: string | null;
  body: string;
  createdAt: Timestamp;
  id: CommentId;
  /**
   * The length of the text the issue tracker sent, before it became Markdown, in UTF-16
   * units.
   */
  originalLength: number;
  updatedAt: Timestamp | null;
  url: string;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TicketComments".
 */
export interface TicketComments {
  commentCount: SafeCount;
  commentScope: PageCursor;
  fetchedAt: Timestamp;
  /**
   * @maxItems 100
   */
  items: TicketComment[];
  key: TicketKey;
  nextCursor: PageCursor | null;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TicketCommentsResponse".
 */
export interface TicketCommentsResponse {
  cursor: EventCursor;
  data: TicketComments;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TicketDetail".
 */
export interface TicketDetail {
  assignee: string | null;
  assigneeId: string | null;
  commentCount: SafeCount;
  commentScope: PageCursor;
  components: string[];
  description: string | null;
  estimate: number | null;
  fetchedAt: Timestamp;
  issueType: string | null;
  /**
   * @maxItems 100
   */
  items: TicketComment[];
  key: TicketKey;
  labels: string[];
  nextCursor: PageCursor | null;
  priority: string | null;
  reporter: string | null;
  reporterId: string | null;
  status: string | null;
  title: string;
  updatedAt: Timestamp | null;
  url: string;
  warnings: string[];
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "TicketDetailResponse".
 */
export interface TicketDetailResponse {
  cursor: EventCursor;
  data: TicketDetail;
  [k: string]: unknown;
}
