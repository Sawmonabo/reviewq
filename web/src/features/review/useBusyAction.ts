import { useState } from "react";
import { describeError } from "../../lib/presentation";

type RunOptions<Result, Notice> = {
  /** Runs after the call succeeds, with its result. */
  readonly onDone?: (result: Result) => void;
  /** The notice a failure shows. Required when the notice is not a sentence. */
  readonly onFailed?: (error: unknown) => Notice;
  /** False once the caller no longer owns the busy state, so the end leaves it alone. */
  readonly isCurrent?: () => boolean;
};

/**
 * One action at a time with a notice: `run` marks the action busy, clears the notice unless
 * `clearOnStart` is false, and shows a failure as the notice. Each caller keeps its own guard
 * before it calls `run`. `run` resolves to the call's result, or `undefined` after a failure.
 */
export function useBusyAction<Notice = string>({ clearOnStart = true } = {}) {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Notice>();

  async function run<Result>(
    call: () => Promise<Result>,
    { onDone, onFailed, isCurrent }: RunOptions<Result, Notice> = {},
  ): Promise<Result | undefined> {
    setBusy(true);
    if (clearOnStart) setNotice(undefined);
    try {
      const result = await call();
      onDone?.(result);
      return result;
    } catch (error) {
      setNotice(onFailed ? onFailed(error) : (describeError(error) as Notice));
      return undefined;
    } finally {
      if (!isCurrent || isCurrent()) setBusy(false);
    }
  }

  return { busy, notice, setNotice, run };
}
