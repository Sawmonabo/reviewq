/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */

import type {EventCursor, SafeCount} from "./ids";
import type {Timestamp} from "./timestamp";

/**
 * How this ReviewQ was started. Only `installed` offers the login switch, Quit and Uninstall.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SystemMode".
 */
export type SystemMode = "installed" | "foreground" | "validation";
/**
 * The login state read back from systemd after the change.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LoginStart".
 */
export interface LoginStart {
  startAtLogin: boolean;
  [k: string]: unknown;
}
/**
 * Turns starting at login on or off. It never starts or stops ReviewQ now.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LoginStartRequest".
 */
export interface LoginStartRequest {
  enabled: boolean;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "LoginStartResponse".
 */
export interface LoginStartResponse {
  cursor: EventCursor;
  data: LoginStart;
  [k: string]: unknown;
}
/**
 * What the System page shows about the running ReviewQ.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SystemFacts".
 */
export interface SystemFacts {
  /**
   * The dashboard address, such as `http://127.0.0.1:8766`.
   */
  address: string;
  /**
   * The size of the data "Also delete my data" removes; null when it cannot be read.
   */
  dataBytes: SafeCount | null;
  /**
   * The data folder for display, with the home folder shortened to `~`.
   */
  dataFolder: string;
  /**
   * The queue's last successful refresh.
   */
  lastRefreshAt: Timestamp | null;
  mode: SystemMode;
  /**
   * Whether the service starts at login; null unless `mode` is `installed`.
   */
  startAtLogin: boolean | null;
  version: string;
  [k: string]: unknown;
}
/**
 * The resource and event head from the same authorized snapshot.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "SystemFactsResponse".
 */
export interface SystemFactsResponse {
  cursor: EventCursor;
  data: SystemFacts;
  [k: string]: unknown;
}
/**
 * Uninstalls ReviewQ, and with `deleteData` also deletes its data once everything else is
 * removed.
 *
 * This interface was referenced by `ApiSchema`'s JSON-Schema
 * via the `definition` "UninstallRequest".
 */
export interface UninstallRequest {
  deleteData: boolean;
}
