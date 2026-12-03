import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type {
  AvailableSkill,
  Catalog,
  Preview,
  Receipt,
  RunPrepareRequest,
} from "../../api/generated/launch";
import type { HostProviderDto } from "../../api/generated/sessions";
import { prepareRun, registerRun } from "../../api/launch";
import { providers } from "../../api/providers";
import { readOverview } from "../../api/review";
import { trackReview } from "../../api/workspace";
import { describeError } from "../../lib/presentation";
import type { Attempt, Open, Retriable } from "./launch-actions";
import { HELD_NOTICE, retry as retryRow, sendStart } from "./launch-actions";
import { targetLabel } from "./launch-row-state";
import type { LaunchMode, LaunchTarget } from "./launch-target";
import { isMergeRequestUrl } from "./merge-request-link";
import type { PendingLaunch } from "./pending-launches";
import {
  holdsNewLaunch,
  pendingLaunches,
  resumedSubmission,
  startRequest,
  watchPendingLaunches,
} from "./pending-launches";
import { useKeptLaunches } from "./useKeptLaunches";

/**
 * Where the launch form is: choosing its merge request, editing the options, showing a preview
 * of each start, or showing the starts it sent, with that preview below them.
 */
type LaunchFormStep =
  | { readonly kind: "choosing" }
  | { readonly kind: "editing" }
  | { readonly kind: "previewed"; readonly preview: PreviewedStarts }
  | {
      readonly kind: "started";
      readonly preview: PreviewedStarts;
      readonly attempts: readonly Attempt[];
    };

/** The previews of the starts, read at the settings revision `revision`. */
type PreviewedStarts = { readonly revision: number; readonly items: readonly Preview[] };

/** The options a preview is prepared with. */
type LaunchOptions = {
  readonly provider: HostProviderDto;
  readonly catalogs: readonly Catalog[] | undefined;
  readonly invocation: "skill" | "custom";
  readonly selectedSkill: { readonly sources: ReadonlyMap<string, AvailableSkill> } | undefined;
  readonly prompt: string;
  readonly context: string;
  readonly args: string;
  readonly model: string;
  readonly effort: string;
};

/**
 * The launch form's step and its requests: tracking an MR by its address, the preview, the
 * starts, a retry from a refused row and registering a session. The earlier launches of the
 * form's MRs hold a new start until their outcome is known.
 */
export function useLaunchSubmit({
  mode,
  targets,
  settingsRevision,
  onOpen,
}: {
  readonly mode: LaunchMode;
  readonly targets: readonly LaunchTarget[];
  readonly settingsRevision: number;
  readonly onOpen: Open;
}) {
  const [step, setStep] = useState<LaunchFormStep>(() =>
    mode === "pick" && targets.length === 0 ? { kind: "choosing" } : { kind: "editing" },
  );
  const registering = useRef(false);
  // Submissions sent and not answered yet: their rows come with their answers.
  const [sending, setSending] = useState<ReadonlySet<string>>(() => new Set());
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string>();
  const pending = useSyncExternalStore(watchPendingLaunches, pendingLaunches);
  const [noReceipt, setNoReceipt] = useState<ReadonlySet<string>>(() => new Set());
  const [earlierResults, setEarlierResults] = useState<
    ReadonlyArray<{ item: PendingLaunch; receipt: Receipt }>
  >([]);
  const attempts = step.kind === "started" ? step.attempts : [];
  const preview = step.kind === "previewed" || step.kind === "started" ? step.preview : undefined;
  const targetIds = new Set(targets.map((target) => target.reviewId));
  const earlier = pending.filter(
    (item) =>
      targetIds.has(item.reviewId) &&
      !sending.has(item.submissionId) &&
      !attempts.some((attempt) => attempt.item.submissionId === item.submissionId),
  );
  const confirmedEarlier = earlierResults.some(
    ({ item, receipt }) =>
      targetIds.has(item.reviewId) && receipt.state === "confirmed" && receipt.runId,
  );
  // Earlier launches of these MRs keep their rows, refused ones included, until they leave.
  const kept = useKeptLaunches(earlier);
  const earlierRows = kept.rows.filter(
    (item) =>
      targetIds.has(item.reviewId) &&
      !attempts.some((attempt) => attempt.item.submissionId === item.submissionId),
  );
  const blocked = confirmedEarlier || earlier.some((item) => holdsNewLaunch(item, noReceipt));
  const request = useRef<AbortController | undefined>(undefined);
  useEffect(() => () => request.current?.abort(), []);
  const currentPreview = preview?.revision === settingsRevision ? preview.items : undefined;

  /** The preview leaves; a form choosing its MR stays choosing. */
  function clearPreview() {
    setStep((current) => (current.kind === "choosing" ? current : { kind: "editing" }));
    setNotice(undefined);
  }

  /** Tracks the MR at `url`, then hands its target to `onTracked`. */
  async function track(
    url: string,
    expectedRevision: string | undefined,
    onTracked: (target: LaunchTarget) => void,
  ) {
    if (
      expectedRevision === undefined ||
      !isMergeRequestUrl(url, providers().gitHosting.mergeRequestLink) ||
      busy
    )
      return;
    setBusy(true);
    setNotice(undefined);
    const controller = new AbortController();
    request.current = controller;
    try {
      const tracked = await trackReview({ expectedRevision, url: url.trim() });
      const overview = await readOverview(tracked.data.reviewId, controller.signal);
      if (controller.signal.aborted) return;
      onTracked({ ...overview.data.review, webUrl: overview.data.webUrl });
    } catch (error) {
      if (!controller.signal.aborted) setNotice(describeError(error));
    } finally {
      setBusy(false);
    }
  }

  async function prepare(options: LaunchOptions) {
    const { provider, catalogs, invocation, selectedSkill, prompt, context, args } = options;
    if (
      busy ||
      blocked ||
      !catalogs?.length ||
      !targets.length ||
      (invocation === "skill" ? !selectedSkill : !prompt.trim())
    )
      return;
    setBusy(true);
    setNotice(undefined);
    const controller = new AbortController();
    request.current = controller;
    try {
      const source = await Promise.all(
        targets.map((target) => {
          const skillChoice = selectedSkill?.sources.get(target.reviewId);
          const reference = `${target.projectPath}!${target.iid}`;
          const resolvedPrompt = expandTicket(prompt, target, reference);
          const resolvedContext = expandTicket(context, target, reference);
          const selectedInvocation: RunPrepareRequest["invocation"] =
            invocation === "custom"
              ? { kind: "custom", prompt: resolvedPrompt }
              : skillChoice && {
                  kind: "skill",
                  name: skillChoice.name,
                  path: skillChoice.path,
                  args: expandTicket(args, target, "").trim() || null,
                };
          if (!selectedInvocation) {
            throw new Error("The selected skill is unavailable in a target checkout.");
          }
          const body: RunPrepareRequest = {
            reviewId: target.reviewId,
            provider,
            context: resolvedContext || null,
            model: options.model || null,
            effort: options.effort || null,
            invocation: selectedInvocation,
          };
          return prepareRun(body, controller.signal);
        }),
      );
      if (!controller.signal.aborted) {
        setStep({ kind: "previewed", preview: { revision: settingsRevision, items: source } });
      }
    } catch (error) {
      if (!controller.signal.aborted) setNotice(describeError(error));
    } finally {
      setBusy(false);
    }
  }

  /** Sends every previewed start; `args` are the skill arguments as typed, kept for Edit. */
  async function start(args: string) {
    if (busy || blocked || !currentPreview || attempts.length) return;
    setBusy(true);
    setNotice(undefined);
    try {
      // Every start is sent at once: the service puts the launches in line and paces them.
      // A launch is remembered before its start is sent, and its row comes with the answer,
      // so no row reads a receipt before its start answered.
      const sent = currentPreview.flatMap((previewed) => {
        const previous = earlier.find((item) => item.reviewId === previewed.reviewId);
        if (previous && holdsNewLaunch(previous, noReceipt)) return [];
        const submissionId = resumedSubmission(previous) ?? crypto.randomUUID();
        const startBody = startRequest(previewed, submissionId);
        const target = targets.find((entry) => entry.reviewId === startBody.reviewId);
        return [
          {
            reviewId: startBody.reviewId,
            submissionId,
            request: startBody,
            title: target?.title ?? startBody.reviewId,
            label: target && targetLabel(target),
            // Kept as typed, with `{ticket}`, for Edit.
            ...(previewed.invocation.kind === "skill" ? { args } : {}),
            sentAt: Date.now(),
          },
        ];
      });
      setSending(new Set(sent.map((item) => item.submissionId)));
      await Promise.all(
        sent.map(async (item) => {
          const attempt = await sendStart(item);
          if (attempt) setStep((current) => withAttempt(current, attempt));
          else setNotice(HELD_NOTICE);
        }),
      );
    } finally {
      setSending(new Set());
      setBusy(false);
    }
  }

  /**
   * Retry from a refused row: the new start's row takes its place, among the panel's starts
   * when `started`, or else among the earlier launches.
   */
  function retry(item: Retriable, started: boolean) {
    const held = retryRow(item, (attempt) => {
      if (!started) kept.replace(item.submissionId, attempt.item);
      else
        setStep((current) =>
          current.kind === "started"
            ? {
                ...current,
                attempts: current.attempts.map((value) =>
                  value.item.submissionId === item.submissionId ? attempt : value,
                ),
              }
            : current,
        );
    });
    if (held) setNotice(held);
  }

  /** A started row left: with none left, the form shows its preview again. */
  function gone(submissionId: string) {
    setStep((current) => {
      if (current.kind !== "started") return current;
      const left = current.attempts.filter((value) => value.item.submissionId !== submissionId);
      return left.length
        ? { ...current, attempts: left }
        : { kind: "previewed", preview: current.preview };
    });
  }

  /** Registers the session `agentSessionId` of `provider` for the MR `active`. */
  async function registerSelected(
    advanced: boolean,
    active: LaunchTarget | undefined,
    agentSessionId: string,
    provider: HostProviderDto,
  ) {
    if (!advanced || !active || !agentSessionId.trim() || busy || registering.current) return;
    registering.current = true;
    const controller = new AbortController();
    request.current = controller;
    const field =
      document.activeElement instanceof HTMLInputElement ? document.activeElement : null;
    setBusy(true);
    setNotice(undefined);
    try {
      const result = await registerRun({
        reviewId: active.reviewId,
        provider,
        agentSessionId: agentSessionId.trim(),
      });
      if (!controller.signal.aborted) onOpen(result.reviewId, result.runId);
    } catch (error) {
      if (controller.signal.aborted) return;
      setNotice(describeError(error));
      if (field)
        requestAnimationFrame(() => {
          if (field.isConnected && document.activeElement === document.body) {
            field.focus({ preventScroll: true });
          }
        });
    } finally {
      registering.current = false;
      setBusy(false);
    }
  }

  return {
    step,
    setStep,
    attempts,
    preview,
    currentPreview,
    busy,
    notice,
    earlier,
    earlierRows,
    blocked,
    clearPreview,
    track,
    prepare,
    start,
    retry,
    gone,
    registerSelected,
    /** An earlier launch's row read `receipt`. */
    heardReceipt(item: PendingLaunch, receipt: Receipt) {
      setNoReceipt((values) => new Set([...values].filter((id) => id !== item.submissionId)));
      if (receipt.state === "confirmed" && receipt.runId) {
        setEarlierResults((known) => [...known, { item, receipt }]);
      }
    },
    /** The service has no receipt of the earlier launch `submissionId`. */
    heardNoReceipt(submissionId: string) {
      setNoReceipt((known) => new Set([...known, submissionId]));
    },
    dropEarlier: kept.drop,
  };
}

/** `step` with the answered start `attempt` among its starts. */
function withAttempt(step: LaunchFormStep, attempt: Attempt): LaunchFormStep {
  if (step.kind === "started") return { ...step, attempts: [...step.attempts, attempt] };
  if (step.kind === "previewed")
    return { kind: "started", preview: step.preview, attempts: [attempt] };
  return step;
}

/**
 * `text` with `{ticket}` replaced by the target's first ticket key, or by `fallback` for an MR
 * with no ticket, so no prompt carries the placeholder itself.
 */
function expandTicket(text: string, target: LaunchTarget, fallback: string) {
  return text.replaceAll("{ticket}", target.tickets[0]?.key ?? fallback);
}
