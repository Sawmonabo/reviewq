import { decodeUtf8, readBoundedBytes } from "./bounded-bytes";
import { request } from "./client";

// The largest saved drawing the page reads; MAX_DRAWING_BYTES in
// crates/reviewq-core/src/reports/drawings.rs is the service's twin.
export const MAX_SAVED_SVG_BYTES = 64 * 1024;

/** A drawing the service saved ahead, or undefined when the reply is not an SVG image. */
export async function readDrawing(reference: string, signal: AbortSignal) {
  const deadline = AbortSignal.any([signal, AbortSignal.timeout(250)]);
  const response = await request(`/drawings/${encodeURIComponent(reference)}`, {
    signal: deadline,
  });
  if (!response.headers.get("content-type")?.startsWith("image/svg+xml")) return;
  return decodeUtf8(await readBoundedBytes(response, MAX_SAVED_SVG_BYTES));
}
