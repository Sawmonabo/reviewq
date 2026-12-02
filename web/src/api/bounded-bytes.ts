const UTF8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const ENCODER = new TextEncoder();

export function decodeUtf8(bytes: Uint8Array): string {
  return UTF8.decode(bytes);
}

/** The length of `text` in UTF-8 bytes. */
export function byteLength(text: string): number {
  return ENCODER.encode(text).length;
}

/** The SHA-256 digest of `bytes` as lower-case hex. */
export async function sha256Hex(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export async function readBoundedBytes(response: Response, limit: number): Promise<Uint8Array> {
  if (response.body === null || response.body.locked || response.bodyUsed) {
    throw new Error("ReviewQ returned no readable response.");
  }
  const reader = response.body.getReader();
  let bytes = new Uint8Array();
  let length = 0;
  try {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) break;
      if (chunk.value.byteLength > limit - length) {
        await reader.cancel();
        throw new ResponseSizeLimit("ReviewQ returned a response larger than requested.");
      }
      const end = length + chunk.value.byteLength;
      if (end > bytes.byteLength) {
        const grown = new Uint8Array(Math.min(limit, Math.max(end, bytes.byteLength * 2)));
        grown.set(bytes);
        bytes = grown;
      }
      bytes.set(chunk.value, length);
      length = end;
    }
    return bytes.subarray(0, length);
  } finally {
    reader.releaseLock();
  }
}

export class ResponseSizeLimit extends Error {}
