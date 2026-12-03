import { watchResources } from "./events";
import { transcriptStreamUrl } from "./transcripts";
import type { SessionAddress } from "./transcripts";

/** A provisional piece of text the agent is writing into an entry. */
export type TranscriptDelta = {
  readonly runId: string;
  readonly sessionKey: string;
  readonly generation: string;
  readonly turnId: string;
  readonly entryId: string;
  readonly block: number;
  readonly offset: number;
  readonly text: string;
  readonly provisional: boolean;
};

export type TranscriptStreamHandlers = {
  /** The first page may be read: once, after 50 ms or at the stream's first notice. */
  readonly start: () => void;
  /** The availability the stream reported before the first page was read. */
  readonly availabilityChanged: (availability: string) => void;
  /** The stream opened (`true`) or stayed interrupted for 2600 ms (`false`). */
  readonly online: (online: boolean) => void;
  /** The stream opened again after an interruption, once the first page was read. */
  readonly resumed: () => void;
  /** A `changed`, `reset` or `availability` notice for this conversation. */
  readonly notice: (kind: string, value: Record<string, unknown>) => void;
  /** A provisional text delta for this conversation. */
  readonly delta: (value: TranscriptDelta) => void;
  /** The conversation's stored history changed, such as a far tool result now placed. */
  readonly invalidated: () => void;
};

export type TranscriptStream = {
  /** Closes the stream and opens it again. */
  readonly reopen: () => void;
  /** Closes the stream and stops every timer and listener. */
  readonly close: () => void;
};

const MAX_EVENT_LENGTH = 150_000;

/**
 * Opens the conversation's event stream. The stream is opened before the first page is read,
 * so the first read and the stream's first availability notice observe the same starting point.
 * It closes while the page is hidden and opens again when it is shown, online or restored.
 */
export function openTranscriptStream(
  address: SessionAddress,
  handlers: TranscriptStreamHandlers,
): TranscriptStream {
  const { runId, sessionKey } = address;
  let initialized = false;
  const firstRead = window.setTimeout(firstPage, 50);
  function firstPage() {
    if (initialized) return;
    initialized = true;
    window.clearTimeout(firstRead);
    handlers.start();
  }
  let stream: EventSource | undefined;
  let pauseTimer: number | undefined;
  let interrupted = false;
  function clearPause() {
    if (pauseTimer !== undefined) window.clearTimeout(pauseTimer);
    pauseTimer = undefined;
  }
  function close() {
    stream?.close();
    stream = undefined;
    clearPause();
  }
  function open() {
    if (document.hidden) {
      close();
      return;
    }
    if (stream && stream.readyState !== EventSource.CLOSED) return;
    close();
    const next = new EventSource(transcriptStreamUrl({ runId, sessionKey }));
    stream = next;
    next.onopen = () => {
      if (stream !== next) return;
      clearPause();
      handlers.online(true);
      if (interrupted && initialized) handlers.resumed();
      interrupted = false;
    };
    next.onerror = () => {
      if (stream !== next) return;
      interrupted = true;
      if (pauseTimer === undefined) {
        pauseTimer = window.setTimeout(() => {
          if (stream === next) handlers.online(false);
        }, 2600);
      }
    };
    for (const kind of ["changed", "reset", "availability", "delta"]) {
      next.addEventListener(kind, (event: MessageEvent<string>) => {
        if (stream !== next) return;
        const value = parseEvent(event.data);
        if (value?.runId !== runId || value.sessionKey !== sessionKey) return;
        if (!initialized && kind !== "delta") {
          if (typeof value.availability === "string")
            handlers.availabilityChanged(value.availability);
          firstPage();
        } else if (kind !== "delta") {
          handlers.notice(kind, value);
        } else if (isDelta(value)) {
          handlers.delta(value);
        }
      });
    }
  }
  open();
  const subscription = watchResources([{ kind: "history", id: sessionKey }], (reason) => {
    if (reason === "visible" || reason === "reset") open();
    else if (reason === "invalidate" && initialized) handlers.invalidated();
  });
  document.addEventListener("visibilitychange", open);
  window.addEventListener("online", open);
  window.addEventListener("pagehide", close);
  window.addEventListener("pageshow", open);
  return {
    reopen() {
      close();
      open();
    },
    close() {
      window.clearTimeout(firstRead);
      close();
      subscription.close();
      document.removeEventListener("visibilitychange", open);
      window.removeEventListener("online", open);
      window.removeEventListener("pagehide", close);
      window.removeEventListener("pageshow", open);
    },
  };
}

function isDelta(
  value: Record<string, unknown>,
): value is Record<string, unknown> & TranscriptDelta {
  return (
    typeof value.generation === "string" &&
    typeof value.turnId === "string" &&
    typeof value.entryId === "string" &&
    typeof value.block === "number" &&
    typeof value.offset === "number" &&
    Number.isSafeInteger(value.offset) &&
    value.offset >= 0 &&
    typeof value.text === "string" &&
    value.provisional === true
  );
}

function parseEvent(source: string): Record<string, unknown> | undefined {
  if (source.length > MAX_EVENT_LENGTH) return;
  try {
    const value: unknown = JSON.parse(source);
    return typeof value === "object" && value !== null
      ? (value as Record<string, unknown>)
      : undefined;
  } catch {
    return undefined;
  }
}
