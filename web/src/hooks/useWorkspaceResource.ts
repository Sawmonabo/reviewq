import { ApiResponseError, ApiTransportError } from "../api/client";
import type { ResourceKey } from "../api/generated/events";
import { useResource } from "./useResource";
import type { ResourceState } from "./useResource";
import { useWorkspaceRecovery } from "./useWorkspaceRecovery";

/** A read whose connection failed with nothing shown yet is `unavailable`; with data it stays loaded. */
type WorkspaceResourceState<T> = ResourceState<T> | { readonly kind: "unavailable" };

export function useWorkspaceResource<T>(
  label: string,
  key: string,
  read: (signal: AbortSignal) => Promise<{ readonly data: T; readonly cursor: string }>,
  resources: readonly ResourceKey[],
  discardOnError?: (error: unknown) => boolean,
) {
  const result = useResource(key, read, resources, discardOnError);
  const connectionFailure = isWorkspaceConnectionFailure(result.errorCause);
  const state = workspaceState(result.state, connectionFailure);
  useWorkspaceRecovery(
    connectionFailure
      ? { kind: "read", label, confirmedAt: result.confirmedAt, retry: result.retryIfIdle }
      : undefined,
  );
  return {
    ...result,
    state,
    error: "error" in state ? state.error : undefined,
    unavailable: state.kind === "unavailable",
  };
}

export function isWorkspaceConnectionFailure(error: unknown) {
  return (
    error instanceof ApiTransportError ||
    (error instanceof ApiResponseError &&
      (error.retryable || error.code === "internal" || error.code === "unauthorized"))
  );
}

function workspaceState<T>(
  state: ResourceState<T>,
  connectionFailure: boolean,
): WorkspaceResourceState<T> {
  if (!connectionFailure) return state;
  if (state.kind === "failed_with_data")
    return { kind: "loaded", data: state.data, confirmedAt: state.confirmedAt };
  return state.kind === "failed" ? { kind: "unavailable" } : state;
}
