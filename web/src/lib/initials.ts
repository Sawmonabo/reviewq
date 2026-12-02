/**
 * How a name becomes the letters of an avatar. Each place keeps the rule it has always drawn:
 * - `first-and-last`: the first letter of the first and the last word, or the first two letters
 *   of a single word, counted in code points;
 * - `first-and-last-utf16`: the same counted in UTF-16 units, with empty words dropped;
 * - `first-two-words`: the first letter of each of the first two words, the name not trimmed;
 * - `first-two-units`: the first two UTF-16 units of the name.
 */
type InitialsRule =
  "first-and-last" | "first-and-last-utf16" | "first-two-words" | "first-two-units";

/** The upper-cased initials of `name` under `rule`; empty when the name has no letters to take. */
export function initials(name: string, rule: InitialsRule): string {
  switch (rule) {
    case "first-and-last": {
      const words = name.trim().split(/\s+/);
      const first = Array.from(words[0]!);
      const letters =
        words.length > 1 ? [first[0], Array.from(words.at(-1)!)[0]] : first.slice(0, 2);
      return letters.join("").toUpperCase();
    }
    case "first-and-last-utf16": {
      const words = name.trim().split(/\s+/).filter(Boolean);
      const letters =
        words.length > 1
          ? `${words[0]?.charAt(0) ?? ""}${words.at(-1)?.charAt(0) ?? ""}`
          : (words[0]?.slice(0, 2) ?? "");
      return letters.toUpperCase();
    }
    case "first-two-words":
      return name
        .split(/\s+/)
        .slice(0, 2)
        .map((part) => part.charAt(0))
        .join("")
        .toUpperCase();
    case "first-two-units":
      return name.slice(0, 2).toUpperCase();
  }
}
