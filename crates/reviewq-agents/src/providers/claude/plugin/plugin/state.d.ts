// The records this plugin keeps in Claude Code's `$.state`, one per key. The manifest names this
// file as its types, and Claude Code's plugin check refuses a key the scripts write that
// `PluginState` does not declare here.

/** The presence's identity for one Claude Code session: written once per generation. */
export type ReviewqPresence = {
  id: string;
  generation: string;
  proof: string;
};

/** The presence's counters for one generation, each only rising. */
export type ReviewqProgress = {
  id: string;
  generation: string;
  sequence: number;
  childSequence: number;
  submitted: number;
  promptSubmitted?: number;
};

/** The delivery offer one copy of the module took, as `id:fence`. */
export type ReviewqDelivery = {
  id: string;
  offer: string;
  copy: string;
};

/** The generation's turn as its copies left it; each handler writes only what its event changed. */
export type ReviewqTurn = {
  id: string;
  generation: string;
  turnId?: string;
  activeTurn?: string | null;
  step?: number | null;
  model?: string;
  effort?: string | null;
  phase?: "working" | "idle" | "failed" | null;
  question?: string | null;
  lastPrompt?: string;
  lastPromptTurn?: string | null;
  lastPromptManual?: boolean;
  /** The turn whose stop call this generation made, at most once per turn. */
  stopCalled?: string | null;
  /** The report on the stop ReviewQ named, kept so a reloaded copy sends the same one. */
  stopReport?: {
    turnId: string;
    end: "aborted" | "answer" | "refusal" | "error" | "not_running" | "refused";
  } | null;
};

/** The copy of the module that opened the presence last. */
export type ReviewqCopy = {
  id: string;
  copy: string;
};

declare module "claude-code" {
  interface PluginState {
    reviewq: {
      companion: ReviewqPresence;
      progress: ReviewqProgress;
      delivery: ReviewqDelivery;
      turn: ReviewqTurn;
      copy: ReviewqCopy;
    };
  }
}
