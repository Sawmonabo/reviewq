import type { InvalidateEvent, ResourceKey } from "./generated/events";

/** What the workspace is told: whether the stream has opened since it last failed. */
type EventConnectionState = "ready" | "reconnecting";
/**
 * The workspace event stream:
 * - `idle`: no stream and no timer, before the first snapshot and after a reset;
 * - `hidden`: closed while the page is hidden;
 * - `connecting`: a stream that has not opened yet;
 * - `open`: a stream that has opened;
 * - `waiting_to_reconnect`: no stream; a timer opens one, backing off from 500 ms to 15 s.
 * `replayPending` marks the 50 ms timer that replays a connecting or open stream from an
 * older snapshot. The reported state is apart: it survives a hidden disconnect.
 */
type StreamCondition = "idle" | "hidden" | "connecting" | "open" | "waiting_to_reconnect";

export type EventConnectionStatus = {
  readonly state: EventConnectionState;
  readonly lastConnectedAt?: number | undefined;
};

type RefreshReason = "invalidate" | "reset" | "visible";

type Listener = {
  readonly keys: readonly ResourceKey[];
  readonly notify: (reason: RefreshReason) => void;
  snapshot?: string;
  delivered?: string;
};
const listeners = new Set<Listener>();
let condition: StreamCondition = "idle";
let replayPending = false;
let stream: EventSource | undefined;
let cursor: string | undefined;
let replayFrom: string | undefined;
let reconnect: number | undefined;
let retryDelay = 500;
let lastConnectedAt: number | undefined;
let status: EventConnectionState = "ready";
let reportStatus: ((status: EventConnectionStatus) => void) | undefined;

export function watchResources(keys: readonly ResourceKey[], notify: Listener["notify"]) {
  const listener: Listener = { keys, notify };
  listeners.add(listener);
  return {
    snapshot(value: string) {
      if (!/^\d+$/.test(value)) return;
      const first = listener.snapshot === undefined;
      listener.snapshot = value;
      if (first && streaming() && cursor && BigInt(value) < BigInt(cursor)) {
        if (!replayFrom || BigInt(value) < BigInt(replayFrom)) replayFrom = value;
        if (!replayPending) {
          reconnect = window.setTimeout(replay, 50);
          replayPending = true;
        }
      } else observeSnapshot(value);
    },
    close() {
      listeners.delete(listener);
    },
  };
}

export function observeSnapshot(value: string) {
  if (!/^\d+$/.test(value) || streaming()) return;
  if (!replayFrom || BigInt(value) < BigInt(replayFrom)) replayFrom = value;
  if (condition !== "waiting_to_reconnect") replay();
}

export function retryWorkspaceEvents() {
  if (status === "reconnecting") replay();
}

export function startWorkspaceEvents(
  onStatus: (status: EventConnectionStatus) => void,
): () => void {
  reportStatus = onStatus;
  function visibility() {
    if (document.hidden) {
      disconnect();
      return;
    }
    if (status === "reconnecting") {
      replay();
      return;
    }
    if (replayFrom !== undefined || cursor !== undefined) replay();
    for (const listener of listeners) listener.notify("visible");
  }
  function networkChanged() {
    if (document.hidden) return;
    if (status === "reconnecting") replay();
    for (const listener of listeners) listener.notify("visible");
  }
  function restore(event: PageTransitionEvent) {
    if (event.persisted) visibility();
  }
  document.addEventListener("visibilitychange", visibility);
  window.addEventListener("online", networkChanged);
  window.addEventListener("offline", networkChanged);
  window.addEventListener("pagehide", disconnect);
  window.addEventListener("pageshow", restore);
  return () => {
    document.removeEventListener("visibilitychange", visibility);
    window.removeEventListener("online", networkChanged);
    window.removeEventListener("offline", networkChanged);
    window.removeEventListener("pagehide", disconnect);
    window.removeEventListener("pageshow", restore);
    disconnect();
    cursor = undefined;
    replayFrom = undefined;
    retryDelay = 500;
    lastConnectedAt = undefined;
    status = "ready";
    reportStatus = undefined;
  };
}

function report(state: EventConnectionState) {
  if (status === state) return;
  status = state;
  reportStatus?.({ state, lastConnectedAt });
}

function disconnect() {
  stream?.close();
  stream = undefined;
  if (reconnect !== undefined) window.clearTimeout(reconnect);
  reconnect = undefined;
  replayPending = false;
  condition = document.hidden ? "hidden" : "idle";
}

function replay() {
  disconnect();
  if (document.hidden) return;
  const from = replayFrom ?? cursor;
  replayFrom = undefined;
  const next = new EventSource(`/api/v1/events${from ? `?after=${encodeURIComponent(from)}` : ""}`);
  stream = next;
  condition = "connecting";
  next.addEventListener("open", () => {
    if (stream !== next) return;
    condition = "open";
    retryDelay = 500;
    lastConnectedAt = Date.now();
    if (status === "ready") return;
    cursor = undefined;
    // A restarted service can reuse an event position. Revalidate active snapshots
    // even if replay has no newer entries, and resume from the new generation.
    for (const entry of listeners) {
      delete entry.snapshot;
      delete entry.delivered;
      entry.notify("visible");
    }
    report("ready");
  });
  next.addEventListener("error", () => {
    if (stream !== next) return;
    disconnect();
    report("reconnecting");
    if (!document.hidden) {
      reconnect = window.setTimeout(replay, retryDelay);
      condition = "waiting_to_reconnect";
      retryDelay = Math.min(15_000, retryDelay * 2);
    }
  });
  next.addEventListener("invalidate", (event: MessageEvent<string>) => {
    const body = parse(event.data) as InvalidateEvent | null;
    if (stream !== next || !Array.isArray(body?.resources) || !/^\d+$/.test(event.lastEventId))
      return;
    const version = BigInt(event.lastEventId);
    if (!cursor || version > BigInt(cursor)) cursor = event.lastEventId;
    for (const entry of listeners) {
      if (
        (entry.snapshot && version <= BigInt(entry.snapshot)) ||
        (entry.delivered && version <= BigInt(entry.delivered))
      )
        continue;
      if (
        body.resources.some((resource) =>
          entry.keys.some(
            (key) =>
              key.kind === resource.kind && (!key.id || !resource.id || key.id === resource.id),
          ),
        )
      ) {
        entry.delivered = event.lastEventId;
        entry.notify("invalidate");
      }
    }
  });
  next.addEventListener("reset", (event: MessageEvent<string>) => {
    if (stream !== next || parse(event.data) === null) return;
    disconnect();
    cursor = undefined;
    replayFrom = undefined;
    for (const entry of listeners) {
      delete entry.snapshot;
      delete entry.delivered;
      entry.notify("reset");
    }
  });
}

function streaming() {
  return condition === "connecting" || condition === "open";
}

function parse(value: string): unknown {
  try {
    return JSON.parse(value);
  } catch {
    return null;
  }
}
