import { decodeUtf8, readBoundedBytes } from "./bounded-bytes";
import { UNAVAILABLE_TEXT } from "../lib/presentation";
import type { Failure } from "./generated/reply";

export class ApiResponseError extends Error {
  readonly code: string;
  readonly retryable: boolean;

  constructor(code: string, message: string, retryable: boolean) {
    super(message);
    this.code = code;
    this.retryable = retryable;
  }
}

export class ApiTransportError extends Error {
  readonly status: number | undefined;

  constructor(message: string, status?: number) {
    super(message);
    this.status = status;
  }
}

let browserProof: Promise<string> | undefined;

export async function read<T>(
  path: string,
  signal: AbortSignal,
  limit?: number,
  headers?: HeadersInit,
): Promise<T> {
  return decode<T>(await request(path, { signal, ...(headers ? { headers } : {}) }), limit);
}

export async function write<T>(
  path: string,
  method: "POST" | "PUT",
  body: unknown,
  signal?: AbortSignal,
): Promise<T> {
  return decode<T>(
    await request(path, {
      method,
      ...(signal ? { signal } : {}),
      ...(body === undefined
        ? {}
        : {
            body: JSON.stringify(body),
            headers: { "Content-Type": "application/json" },
          }),
    }),
  );
}

export async function request(
  path: string,
  options: RequestInit = {},
  allowedStatus?: number,
): Promise<Response> {
  const headers = new Headers(options.headers);
  const method = options.method?.toUpperCase() ?? "GET";
  const reading = method === "GET" || method === "HEAD";
  const url = `/api/v1${path}`;
  let response: Response;
  for (let attempt = 0; ; attempt++) {
    options.signal?.throwIfAborted();
    const active = reading ? undefined : requireBrowserProof();
    if (active) headers.set("X-ReviewQ-CSRF", await active);
    options.signal?.throwIfAborted();
    response = await fetchLocal(url, { ...options, headers });

    // The service marks a proof rejection before running the operation.
    if (
      !active ||
      response.status !== 403 ||
      response.headers.get("X-ReviewQ-CSRF-Rejected") !== "1"
    )
      break;
    if (browserProof === active) browserProof = undefined;
    if (attempt > 0 || (options.body != null && typeof options.body !== "string")) break;
    void response.body?.cancel().catch(() => {});
  }
  if (!response.ok && response.status !== allowedStatus) throw await apiError(response);
  return response;
}

export function queryString(
  values: Readonly<
    Record<string, string | number | boolean | readonly string[] | null | undefined>
  >,
): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(values)) {
    if (value === null || value === undefined) continue;
    if (typeof value === "object") {
      for (const item of value) params.append(key, item);
    } else {
      params.set(key, String(value));
    }
  }
  return params.size ? `?${params}` : "";
}

async function decode<T>(response: Response, limit = 12 * 1024 * 1024): Promise<T> {
  const bytes = await readBoundedBytes(response, limit).catch(transportFailure);
  return JSON.parse(decodeUtf8(bytes)) as T;
}

function requireBrowserProof(): Promise<string> {
  browserProof ??= readBrowserProof().catch((error: unknown) => {
    browserProof = undefined;
    throw error;
  });
  return browserProof;
}

export async function readBrowserProof(signal?: AbortSignal): Promise<string> {
  const response = await fetchLocal("/api/v1/session", {
    cache: "no-store",
    signal: signal ?? null,
  });
  if (!response.ok) throw await apiError(response);
  const payload: unknown = await response.json().catch(transportFailure);
  if (
    typeof payload === "object" &&
    payload !== null &&
    "data" in payload &&
    typeof payload.data === "object" &&
    payload.data !== null &&
    "csrfToken" in payload.data &&
    typeof payload.data.csrfToken === "string" &&
    /^[A-Za-z0-9_-]{43}$/.test(payload.data.csrfToken)
  ) {
    return payload.data.csrfToken;
  }
  throw new Error("ReviewQ returned an invalid browser proof.");
}

function fetchLocal(url: string, options: RequestInit): Promise<Response> {
  return fetch(url, {
    ...options,
    mode: "same-origin",
    credentials: "omit",
    redirect: "error",
  }).catch(transportFailure);
}

function transportFailure(error: unknown): never {
  if (error instanceof TypeError) throw new ApiTransportError("Could not reach ReviewQ.");
  throw error;
}

async function apiError(response: Response): Promise<Error> {
  const payload: unknown = await response.json().catch((error: unknown) => {
    if (error instanceof DOMException && error.name === "AbortError") throw error;
    return null;
  });
  const body = failure(payload);
  if (body) return new ApiResponseError(body.error.code, body.error.message, body.error.retryable);
  if (response.status >= 500)
    return new ApiTransportError("ReviewQ is unavailable.", response.status);
  return new Error(UNAVAILABLE_TEXT);
}

/** A ReviewQ error body: a `cursor` key, of any value, and the error's code, message and retry flag. */
function failure(payload: unknown): Failure | undefined {
  if (typeof payload !== "object" || payload === null || !("cursor" in payload)) return undefined;
  const error = "error" in payload ? payload.error : undefined;
  if (typeof error !== "object" || error === null) return undefined;
  const { code, message, retryable } = error as Record<string, unknown>;
  if (typeof code !== "string" || typeof message !== "string" || typeof retryable !== "boolean")
    return undefined;
  return payload as Failure;
}
