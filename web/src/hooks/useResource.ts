import { useCallback, useEffect, useEffectEvent, useRef, useState } from "react";
import { observeSnapshot, watchResources } from "../api/events";
import type { ResourceKey } from "../api/generated/events";
import { describeError } from "../lib/presentation";

type Envelope<T> = { readonly data: T; readonly cursor: string };
/** What a read has shown for one key: nothing yet, its data, its failure, or both. */
export type ResourceState<T> =
  | { readonly kind: "pending" }
  | { readonly kind: "loaded"; readonly data: T; readonly confirmedAt: number }
  | { readonly kind: "failed"; readonly error: string; readonly cause: unknown }
  | {
      readonly kind: "failed_with_data";
      readonly data: T;
      readonly confirmedAt: number;
      readonly error: string;
      readonly cause: unknown;
    };
type Result<T> = { readonly key: string; readonly state: ResourceState<T> };

export function useResource<T>(
  key: string,
  read: (signal: AbortSignal) => Promise<Envelope<T>>,
  resources: readonly ResourceKey[] = [],
  discardOnError?: (error: unknown) => boolean,
) {
  const [result, setResult] = useState<Result<T>>();
  const [epoch, setEpoch] = useState(0);
  const inFlight = useRef<AbortController | undefined>(undefined);
  const retry = useCallback(() => setEpoch((value) => value + 1), []);
  const retryIfIdle = useCallback(() => {
    if (!inFlight.current) retry();
  }, [retry]);
  const readCurrent = useEffectEvent(read);
  const discard = useEffectEvent((error: unknown) => discardOnError?.(error) ?? false);
  const keys = JSON.stringify(resources);
  const lease = useRef<ReturnType<typeof watchResources> | undefined>(undefined);

  useEffect(() => {
    const entries = JSON.parse(keys) as ResourceKey[];
    if (!entries.length) return;
    let timer: number | undefined;
    const registered = watchResources(entries, () => {
      if (timer === undefined) {
        timer = window.setTimeout(() => {
          timer = undefined;
          setEpoch((value) => value + 1);
        }, 85);
      }
    });
    lease.current = registered;
    return () => {
      registered.close();
      if (lease.current === registered) lease.current = undefined;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [key, keys]);

  useEffect(() => {
    const controller = new AbortController();
    const registered = lease.current;
    inFlight.current = controller;
    function settle() {
      if (inFlight.current === controller) inFlight.current = undefined;
    }
    function hide() {
      if (inFlight.current === controller) controller.abort();
    }
    function restore(event: PageTransitionEvent) {
      if (event.persisted && controller.signal.aborted) setEpoch((value) => value + 1);
    }
    window.addEventListener("pagehide", hide);
    window.addEventListener("pageshow", restore);
    void readCurrent(controller.signal).then(
      ({ data, cursor }) => {
        settle();
        if (controller.signal.aborted) return;
        setResult({ key, state: { kind: "loaded", data, confirmedAt: Date.now() } });
        if (registered) registered.snapshot(cursor);
        else observeSnapshot(cursor);
      },
      (error: unknown) => {
        settle();
        if (!controller.signal.aborted) {
          const retain = !discard(error);
          setResult((previous) => {
            const kept = retain && previous?.key === key ? previous.state : undefined;
            const failure = {
              error: describeError(error, "ReviewQ could not load this information."),
              cause: error,
            };
            return {
              key,
              state:
                kept && "data" in kept
                  ? {
                      kind: "failed_with_data",
                      data: kept.data,
                      confirmedAt: kept.confirmedAt,
                      ...failure,
                    }
                  : { kind: "failed", ...failure },
            };
          });
        }
      },
    );
    return () => {
      controller.abort();
      settle();
      window.removeEventListener("pagehide", hide);
      window.removeEventListener("pageshow", restore);
    };
  }, [key, keys, epoch]);

  const state: ResourceState<T> = result?.key === key ? result.state : { kind: "pending" };
  return {
    ...(state.kind === "pending" ? {} : { key }),
    ...("data" in state ? { data: state.data, confirmedAt: state.confirmedAt } : {}),
    ...("error" in state ? { error: state.error, errorCause: state.cause } : {}),
    state,
    pending: state.kind === "pending",
    retry,
    retryIfIdle,
  };
}
