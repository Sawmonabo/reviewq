type Draft = { readonly key: string; readonly label: string; readonly text: string };
type Snapshot = { readonly entries: readonly Draft[]; readonly full: boolean };
/**
 * One draft's state, read from the saved entry and the copy frozen while it is sent:
 * - `none`: neither;
 * - `saved`: the entry only;
 * - `frozen`: both, the same object, so an accepted send deletes the entry;
 * - `edited_while_frozen`: both, different, so the edit outlives the send;
 * - `cleared_while_frozen`: the frozen copy only.
 */
type DraftState = "none" | "saved" | "frozen" | "edited_while_frozen" | "cleared_while_frozen";

const MAX_DRAFTS = 128;
const MAX_BYTES = 8 * 1024 * 1024;
const ENTRY_BYTES = 256;

export class DraftStore {
  #entries = new Map<string, Draft>();
  #pending = new Map<string, Draft>();
  #listeners = new Set<() => void>();
  #snapshot: Snapshot = { entries: [], full: false };

  getSnapshot = () => this.#snapshot;
  isFull = () => this.#snapshot.full;
  count = () => this.#snapshot.entries.length;

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  set(key: string, label: string, text: string): boolean {
    const current = this.#entries.get(key);
    if (current?.text === text && current.label === label) return true;
    const frozen = this.#pending.get(key);
    const alreadyShared = current === frozen;
    const charge = this.#budget();
    const next = text ? { key, label, text } : undefined;
    const subtract = current && !alreadyShared ? size(current) : 0;
    const count = charge.count - (current && !alreadyShared ? 1 : 0) + (next ? 1 : 0);
    if (next && (charge.bytes - subtract + size(next) > MAX_BYTES || count > MAX_DRAFTS)) {
      this.#publish(true);
      return false;
    }
    if (next) this.#entries.set(key, next);
    else this.#entries.delete(key);
    this.#publish(this.#snapshot.full && !released(current, frozen, next));
    return true;
  }

  freeze(key: string): Draft | undefined {
    const value = this.#entries.get(key);
    if (!value || this.#state(key) !== "saved") return;
    this.#pending.set(key, value);
    return value;
  }

  finish(key: string, accepted: boolean) {
    if (accepted && this.#state(key) === "frozen") this.#entries.delete(key);
    this.#pending.delete(key);
    this.#publish(false);
  }

  #state(key: string): DraftState {
    const entry = this.#entries.get(key);
    const frozen = this.#pending.get(key);
    if (!frozen) return entry ? "saved" : "none";
    if (!entry) return "cleared_while_frozen";
    return entry === frozen ? "frozen" : "edited_while_frozen";
  }

  #budget() {
    const values = new Set([...this.#entries.values(), ...this.#pending.values()]);
    let bytes = 0;
    for (const draft of values) bytes += size(draft);
    return { count: values.size, bytes };
  }

  #publish(full: boolean) {
    this.#snapshot = { entries: [...this.#entries.values()], full };
    for (const listener of this.#listeners) listener();
  }
}

function size(draft: Draft) {
  return ENTRY_BYTES + 2 * (draft.key.length + draft.label.length + draft.text.length);
}

function released(before: Draft | undefined, frozen: Draft | undefined, after: Draft | undefined) {
  return before !== undefined && before !== frozen && (!after || size(after) < size(before));
}
