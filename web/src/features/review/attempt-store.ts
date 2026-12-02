/**
 * Attempts kept by key outside the component that made them, so a form drawn again finds its
 * own attempt. Every change notifies the subscribers.
 */
export class AttemptStore<T> {
  readonly #entries = new Map<string, T>();
  readonly #listeners = new Set<() => void>();

  get(key: string) {
    return this.#entries.get(key);
  }

  set(key: string, value: T | undefined) {
    if (value === undefined) this.#entries.delete(key);
    else this.#entries.set(key, value);
    for (const listener of this.#listeners) listener();
  }

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };
}
