import type { TranscriptItem, TranscriptPage } from "../../../api/generated/transcripts";
import type { TranscriptDelta } from "../../../api/transcript-stream";
import { PAGE_LIMIT } from "./timeline-window";

/** Text the agent is still writing into an item that no read page holds yet. */
type Provisional = {
  readonly entryId: string;
  readonly turnId: string;
  readonly text: string;
  readonly bytes: number;
};

/**
 * What the conversation's reads have shown. The values are independent: a read can run
 * while newer text waits, and an earlier failure stays shown while a retry reads.
 */
type TranscriptLoadState = {
  readonly pages: readonly TranscriptPage[];
  readonly loading: boolean;
  readonly error: { readonly message: string; readonly connection: boolean } | undefined;
  readonly online: boolean;
  readonly availability: string | undefined;
  readonly updated: number | undefined;
  readonly waiting: boolean;
  readonly live: Provisional | undefined;
};

/** Where a read page goes among the pages already held. */
export type PagePlacement =
  | {
      /** The page replaces the window; `pages` is the window it becomes. */
      readonly kind: "replace";
      readonly pages: readonly TranscriptPage[];
      /** The focused diagram's item whose provisional text stays while the page lacks it. */
      readonly keepLiveFor: string | undefined;
    }
  | { readonly kind: "older" }
  | { readonly kind: "newer"; readonly dropLive: boolean };

type TranscriptLoadMove =
  | { readonly type: "readCancelled"; readonly held: boolean }
  | { readonly type: "pageOpened"; readonly page: TranscriptPage; readonly updated: number }
  | { readonly type: "readStarted" }
  | { readonly type: "newerHeld" }
  | {
      readonly type: "pageRead";
      readonly page: TranscriptPage;
      readonly updated: number;
      readonly waiting: boolean;
      readonly placement: PagePlacement;
    }
  | {
      readonly type: "readFailed";
      readonly error: { readonly message: string; readonly connection: boolean };
    }
  | { readonly type: "readEnded"; readonly held: boolean }
  | {
      /** Read again around them: the items of `generation` that waited for a tool's call. */
      readonly type: "itemsRefilled";
      readonly generation: string;
      readonly items: ReadonlyMap<string, TranscriptItem>;
    }
  | { readonly type: "liveText"; readonly delta: TranscriptDelta; readonly bytes: number }
  | { readonly type: "availabilityChanged"; readonly availability: string }
  | { readonly type: "streamOpened" }
  | { readonly type: "streamPaused" };

export const INITIAL_LOAD_STATE: TranscriptLoadState = {
  pages: [],
  loading: false,
  error: undefined,
  online: true,
  availability: undefined,
  updated: undefined,
  waiting: false,
  live: undefined,
};

export function transcriptLoad(
  state: TranscriptLoadState,
  move: TranscriptLoadMove,
): TranscriptLoadState {
  switch (move.type) {
    case "readCancelled":
      return withValues(state, { loading: false, waiting: move.held || state.waiting });
    case "pageOpened":
      return withValues(state, {
        availability: move.page.availability,
        updated: move.updated,
        loading: false,
        waiting: false,
        error: undefined,
        pages: [move.page],
        live: undefined,
      });
    case "readStarted":
      return withValues(state, { loading: true });
    case "newerHeld":
      return withValues(state, { waiting: true });
    case "pageRead":
      return withValues(state, {
        availability: move.page.availability,
        updated: move.updated,
        error: undefined,
        waiting: move.waiting,
        ...placePage(state, move.page, move.placement),
      });
    case "readFailed":
      return withValues(state, { error: move.error });
    case "readEnded":
      return withValues(state, { loading: false, waiting: move.held || state.waiting });
    case "itemsRefilled":
      return withValues(state, { pages: refilled(state.pages, move.generation, move.items) });
    case "liveText":
      return withValues(state, { live: withDelta(state.live, move.delta, move.bytes) });
    case "availabilityChanged":
      return withValues(state, { availability: move.availability });
    case "streamOpened":
      return withValues(state, { online: true });
    case "streamPaused":
      return withValues(state, { online: false });
  }
}

/** The state with `values` applied, or the same state when no value changes, so no render runs. */
function withValues(
  state: TranscriptLoadState,
  values: Partial<TranscriptLoadState>,
): TranscriptLoadState {
  const keys = Object.keys(values) as (keyof TranscriptLoadState)[];
  return keys.every((key) => Object.is(state[key], values[key])) ? state : { ...state, ...values };
}

function placePage(
  state: TranscriptLoadState,
  page: TranscriptPage,
  placement: PagePlacement,
): Pick<TranscriptLoadState, "pages" | "live"> {
  if (placement.kind === "older")
    return { pages: [page, ...state.pages].slice(0, PAGE_LIMIT), live: state.live };
  if (placement.kind === "newer")
    return {
      pages: [...state.pages, page].slice(-PAGE_LIMIT),
      live: placement.dropLive ? undefined : state.live,
    };
  const current = state.live;
  const keep =
    current !== undefined &&
    current.entryId === placement.keepLiveFor &&
    !page.items.some((item) => item.entryId === current.entryId);
  return { pages: placement.pages, live: keep ? current : undefined };
}

/** The pages with each waiting item of `generation` that `items` holds replaced in place. */
function refilled(
  pages: readonly TranscriptPage[],
  generation: string,
  items: ReadonlyMap<string, TranscriptItem>,
) {
  let changed = false;
  const next = pages.map((page) => {
    if (page.generation !== generation) return page;
    let replaced = false;
    const kept = page.items.map((item) => {
      const fresh = item.pendingLocator ? items.get(item.entryId) : undefined;
      if (!fresh) return item;
      replaced = true;
      return fresh;
    });
    if (!replaced) return page;
    changed = true;
    return { ...page, items: kept };
  });
  return changed ? next : pages;
}

function withDelta(current: Provisional | undefined, value: TranscriptDelta, bytes: number) {
  if (!current || current.entryId !== value.entryId || current.turnId !== value.turnId) {
    return value.offset === 0
      ? { entryId: value.entryId, turnId: value.turnId, text: value.text, bytes }
      : current;
  }
  return current.bytes === value.offset
    ? { ...current, text: current.text + value.text, bytes: current.bytes + bytes }
    : current;
}
