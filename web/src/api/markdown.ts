import { request } from "./client";
import { decodeUtf8, readBoundedBytes } from "./bounded-bytes";
import type { MarkdownCuts, MarkdownCutsResponse } from "./generated/markdown";

/** The windows of a text the page holds, cut by the service. No text comes back. */
export async function cutMarkdown(text: string, signal: AbortSignal): Promise<MarkdownCuts> {
  const response = await request("/markdown/cut", {
    method: "POST",
    body: text,
    headers: { "Content-Type": "text/markdown; charset=utf-8" },
    signal,
  });
  const bytes = await readBoundedBytes(response, 12 * 1024 * 1024);
  return (JSON.parse(decodeUtf8(bytes)) as MarkdownCutsResponse).data;
}
