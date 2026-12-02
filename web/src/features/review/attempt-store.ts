/** What one owner of a store asks of it beyond keeping every attempt. */
type AttemptStoreOptions<T> = {
  /** Whether an attempt is kept while no one listens; every attempt is kept when absent. */
  readonly keep?: (value: T) => boolean;
  /** Told the store's size after every change, and after the prune when the last listener leaves. */
  readonly onSize?: (store: AttemptStore<T>, size: number) => void;
};

/**
 * Attempts kept by key outside the component that made them, so a form drawn again finds its
 * own attempt. Every change makes a new snapshot and notifies the subscribers.
 */
export class AttemptStore<T> {
  #entries: ReadonlyMap<string, T> = new Map();
  readonly #listeners = new Set<() => void>();
  readonly #keep: ((value: T) => boolean) | undefined;
  readonly #onSize: ((store: AttemptStore<T>, size: number) => void) | undefined;

  constructor({ keep, onSize }: AttemptStoreOptions<T> = {}) {
    this.#keep = keep;
    this.#onSize = onSize;
  }

  get(key: string) {
    return this.#entries.get(key);
  }

  getSnapshot = () => this.#entries;

  set(key: string, value: T | undefined) {
    const next = new Map(this.#entries);
    if (value !== undefined && (this.#listeners.size || (this.#keep?.(value) ?? true)))
      next.set(key, value);
    else next.delete(key);
    this.#entries = next;
    this.#onSize?.(this, next.size);
    for (const listener of this.#listeners) listener();
  }

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
      const keep = this.#keep;
      if (this.#listeners.size || !keep) return;
      this.#entries = new Map([...this.#entries].filter(([, value]) => keep(value)));
      this.#onSize?.(this, this.#entries.size);
    };
  };
}
