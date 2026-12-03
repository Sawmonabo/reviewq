import type { QuoteRef } from "../../../api/generated/reports";

/** A quote kept in the feedback draft, with where it sits in the report when it was chosen. */
export type Quote = { readonly text: string; readonly reference: QuoteRef | null };

/** The quote a stored draft holds, or nothing when the stored text is not one. */
export function readQuote(value: string): Quote | undefined {
  if (!value) return;
  try {
    const candidate: unknown = JSON.parse(value);
    if (
      !candidate ||
      typeof candidate !== "object" ||
      !("text" in candidate) ||
      !("reference" in candidate) ||
      typeof candidate.text !== "string"
    )
      return;
    const reference = candidate.reference;
    if (reference === null) return { text: candidate.text, reference };
    if (
      reference &&
      typeof reference === "object" &&
      "offset" in reference &&
      typeof reference.offset === "number" &&
      Number.isSafeInteger(reference.offset) &&
      reference.offset >= 0 &&
      "length" in reference &&
      reference.length === [...candidate.text].length &&
      "unit" in reference &&
      reference.unit === "unicode_codepoints"
    ) {
      return {
        text: candidate.text,
        reference: { offset: reference.offset, length: reference.length, unit: reference.unit },
      };
    }
  } catch {
    // A discarded or malformed memory-only draft has no valid quote.
  }
}
