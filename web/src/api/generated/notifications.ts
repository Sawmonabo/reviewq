/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {
  EventCursor,
  MergeRequestIid,
  PageCursor,
  ProviderId,
  ResourceId,
  ReviewId,
  RunId,
  SafeCount,
  SessionKey,
  TicketKey
} from "./ids";
import type {Timestamp} from "./timestamp";

/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "BrowserFrame".
 */
export type BrowserFrame =
  | {
      csrfToken: string;
      type: "hello";
    }
  | {
      notificationId: ResourceId;
      type: "accept";
    }
  | {
      notificationId: ResourceId;
      type: "decline";
    }
  | {
      notificationId: ResourceId;
      type: "displayed";
    }
  | {
      notificationId: ResourceId;
      type: "failed";
    };
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "DesktopFrame".
 */
export type DesktopFrame =
  | {
      type: "ready";
      [k: string]: unknown;
    }
  | {
      body: string;
      eventCount: number;
      notificationId: string;
      title: string;
      type: "offer";
      [k: string]: unknown;
    }
  | {
      notificationId: string;
      type: "display";
      [k: string]: unknown;
    }
  | {
      notificationId: string;
      type: "cancel";
      [k: string]: unknown;
    };
/**
 * What a notification tells.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationKind".
 */
export type NotificationKind =
  | "reply"
  | "edited_reply"
  | "resolved"
  | "reopened"
  | "new_head"
  | "approval_withdrawn"
  | "agent_question"
  | "agent_permission"
  | "agent_failure"
  | "quota"
  | "report_ready"
  | "report_failed"
  | "action_needs_input"
  | "followup_ready"
  | "followup_needs_input";
/**
 * Where a notification comes from. A notification from Git hosting or an agent also names
 * its provider.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationSource".
 */
export type NotificationSource = "git_hosting" | "agent" | "report" | "action" | "followup" | "service";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Tab".
 */
export type Tab = "changes" | "agent" | "findings" | "overview";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationAction".
 */
export type NotificationAction = "read" | "unread" | "dismiss";
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "Notification".
 */
export interface Notification {
  desktopReason: string | null;
  desktopStatus: string | null;
  eventRef: ResourceId | null;
  id: ResourceId;
  kind: NotificationKind;
  label: string;
  notifiedAt: Timestamp | null;
  occurredAt: Timestamp;
  /**
   * The Git hosting provider or the agent, for those two sources only.
   */
  provider: ProviderId | null;
  readAt: Timestamp | null;
  reviewId: ReviewId;
  runId: RunId | null;
  sessionKey: SessionKey | null;
  source: NotificationSource;
  tab: Tab;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationDetail".
 */
export interface NotificationDetail {
  dismissed: boolean;
  item: Notification;
  reviewContext: ReviewContext;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ReviewContext".
 */
export interface ReviewContext {
  iid: MergeRequestIid;
  ourComments: SafeCount;
  personalApproval: boolean | null;
  projectPath: string;
  reviewId: ReviewId;
  /**
   * @maxItems 16
   */
  ticketKeys:
    | []
    | [TicketKey]
    | [TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey]
    | [TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey, TicketKey]
    | [
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey
      ]
    | [
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey
      ]
    | [
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey
      ]
    | [
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey
      ]
    | [
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey
      ]
    | [
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey,
        TicketKey
      ];
  ticketTitle: string | null;
  title: string;
  unreadReplies: SafeCount;
  [k: string]: unknown;
}
/**
 * A bounded compact list with a required nullable keyset continuation.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationPage".
 */
export interface NotificationPage {
  /**
   * @maxItems 100
   */
  items: Notification[];
  nextCursor: PageCursor | null;
  /**
   * @maxItems 100
   */
  reviewContexts: ReviewContext[];
  unreadEventCount: SafeCount;
  unreadMrCount: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationPageResponse".
 */
export interface NotificationPageResponse {
  cursor: EventCursor;
  data: NotificationPage;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationStateRequest".
 */
export interface NotificationStateRequest {
  action: NotificationAction;
  ids: ResourceId[];
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "NotificationStateResponse".
 */
export interface NotificationStateResponse {
  cursor: EventCursor;
  data: StateResult;
  [k: string]: unknown;
}
/**
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "StateResult".
 */
export interface StateResult {
  affectedIds: ResourceId[];
  unreadEventCount: SafeCount;
  unreadMrCount: SafeCount;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "ViewNotificationResponse".
 */
export interface ViewNotificationResponse {
  cursor: EventCursor;
  data: NotificationDetail;
  [k: string]: unknown;
}
