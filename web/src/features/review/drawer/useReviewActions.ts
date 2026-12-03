import { useRef } from "react";
import type { Dispatch, SetStateAction } from "react";
import { cancelRecovery, changeFollowup, saveDecision, terminal } from "../../../api/review";
import type { Disposition } from "../../../api/generated/decisions";
import type { Enrollment } from "../../../api/generated/followups";
import type { ReviewOverview } from "../../../api/generated/queue";
import type { Episode, RunDetail, SessionSummary } from "../../../api/generated/sessions";
import { agentShortLabel, providerLabel } from "../../../api/providers";
import { describeError, readable } from "../../../lib/presentation";
import { useBusyAction } from "../useBusyAction";
import type { AttentionSnapshot } from "./attention";

/** What the drawer shows after an action, for the selection `key` it ran in. */
type Outcome = { readonly key: string; readonly message: string; readonly terminal?: string };
type Inputs = {
  readonly overview: ReviewOverview;
  readonly run: RunDetail | undefined;
  readonly session: SessionSummary | undefined;
  readonly scope: string;
  readonly selected: boolean;
  readonly canMutate: boolean;
  readonly snapshot: AttentionSnapshot | undefined;
  readonly acknowledgement: AttentionSnapshot | undefined;
  readonly setAcknowledgement: Dispatch<SetStateAction<AttentionSnapshot | undefined>>;
  readonly changedSinceCapture: boolean;
  readonly episode: Episode | null | undefined;
  readonly monitor: Enrollment["monitor"] | undefined;
  readonly onRecoveryChanged: () => void;
  readonly onMonitorChanged: () => void;
  readonly onReload: () => void;
};

/**
 * The drawer's five actions, one at a time. An outcome stays shown while the next action runs,
 * so a copied command stays visible during a second copy.
 */
export function useReviewActions({
  overview,
  run,
  session,
  scope,
  selected,
  canMutate,
  snapshot,
  acknowledgement,
  setAcknowledgement,
  changedSinceCapture,
  episode,
  monitor,
  onRecoveryChanged,
  onMonitorChanged,
  onReload,
}: Inputs) {
  const { review } = overview;
  const mutation = useRef(false);
  const action = useBusyAction<Outcome>({ clearOnStart: false });
  const { setNotice } = action;
  const failed = (error: unknown): Outcome => ({ key: scope, message: describeError(error) });

  async function commandFor(kind: "open" | "copy") {
    if (!selected || !run || !session || mutation.current) return;
    mutation.current = true;
    await action.run(
      async (): Promise<Outcome> => {
        const result = await terminal(run.runId, session.sessionKey, kind === "open");
        if (result.state !== "command")
          return {
            key: scope,
            message: {
              restore_checkout: "Restore the saved working directory to open this session.",
              configure_provider: `Set up ${providerLabel(session.provider)} to open this session.`,
              foreground_claude: `Bring the existing ${agentShortLabel(session.provider)} session to the foreground.`,
              inspect_parent: "Open the parent session to inspect this child.",
            }[result.state],
          };
        let message = result.opened ? "Opened terminal." : "Run this command in the terminal.";
        if (kind === "copy") {
          try {
            await navigator.clipboard.writeText(result.command);
            message = "Terminal command copied.";
          } catch {
            message = "Copy failed. Copy the exact session command below.";
          }
        }
        return { key: scope, message, terminal: result.command };
      },
      { onDone: setNotice, onFailed: failed },
    );
    mutation.current = false;
  }

  async function decide(disposition: Disposition) {
    if (mutation.current || !canMutate) return;
    if (disposition !== "needs_review" && snapshot) {
      setAcknowledgement({ ...snapshot, disposition });
      return;
    }
    mutation.current = true;
    await action.run(
      () =>
        saveDecision(review.reviewId, {
          submissionId: crypto.randomUUID(),
          expectedRevision: overview.decisionRevision,
          expectedSettingsRevision: overview.settingsRevision,
          sourceSha: review.sourceSha,
          disposition,
        }),
      {
        onDone: (result) => {
          setNotice({
            key: scope,
            message: dispositionMessage(result.disposition, "Local review record cleared."),
          });
          onReload();
        },
        onFailed: failed,
      },
    );
    mutation.current = false;
  }

  async function confirmAttention() {
    if (!acknowledgement || changedSinceCapture || mutation.current) return;
    const { checkpointId, expectedRevision, expectedSettingsRevision, sourceSha, disposition } =
      acknowledgement;
    mutation.current = true;
    await action.run(
      () => {
        const basis = {
          submissionId: crypto.randomUUID(),
          checkpointId,
          expectedRevision,
          expectedSettingsRevision,
          sourceSha,
        };
        return saveDecision(review.reviewId, disposition ? { ...basis, disposition } : basis);
      },
      {
        onDone: () => {
          setAcknowledgement(undefined);
          setNotice({
            key: scope,
            message: dispositionMessage(disposition, "Follow-up checkpoint saved."),
          });
          onReload();
        },
        onFailed: (error) => {
          setAcknowledgement(undefined);
          onReload();
          return failed(error);
        },
      },
    );
    mutation.current = false;
  }

  async function stopRecovery() {
    if (!selected || !run || !session || !episode || mutation.current) return;
    mutation.current = true;
    await action.run(
      () =>
        cancelRecovery(run.runId, session.sessionKey, {
          episodeId: episode.episodeId,
          expectedRevision: episode.revision,
        }),
      {
        onDone: (result) => {
          setNotice({ key: scope, message: `Recovery · ${readable(result.state)}` });
          onRecoveryChanged();
        },
        onFailed: failed,
      },
    );
    mutation.current = false;
  }

  async function checkMonitoredChanges() {
    if (
      mutation.current ||
      !canMutate ||
      monitor?.state !== "enabled" ||
      review.personalApproval === true
    )
      return;
    mutation.current = true;
    await action.run(
      () =>
        changeFollowup(review.reviewId, "review-now", {
          expectedGeneration: monitor.generation,
          submissionId: crypto.randomUUID(),
        }),
      {
        onDone: (result) => {
          setNotice({
            key: scope,
            message: result.batchId
              ? "Selected updates queued for the review agent."
              : `Auto-review · ${readable(result.state)}`,
          });
          onMonitorChanged();
        },
        onFailed: failed,
      },
    );
    mutation.current = false;
  }

  return {
    busy: action.busy,
    outcome: action.notice,
    commandFor,
    decide,
    confirmAttention,
    stopRecovery,
    checkMonitoredChanges,
  };
}

/** What a saved decision says, with `otherwise` for a decision that sets no disposition. */
function dispositionMessage(disposition: Disposition | null | undefined, otherwise: string) {
  return disposition === "reviewed"
    ? "Review marked complete."
    : disposition === "waiting_author"
      ? "Waiting on author."
      : otherwise;
}
