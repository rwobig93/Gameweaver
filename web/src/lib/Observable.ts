/** A value holder that works as a `useSyncExternalStore` source; snapshots are replaced, never mutated. */
export class Observable<T> {
	#value: T;
	readonly #listeners = new Set<() => void>();

	public constructor(initial: T) {
		this.#value = initial;
	}

	public get value(): T {
		return this.#value;
	}

	public set(next: T): void {
		if (Object.is(next, this.#value)) {
			return;
		}
		this.#value = next;
		for (const listener of [...this.#listeners]) {
			listener();
		}
	}

	/** Stable across renders so it can be passed straight to `useSyncExternalStore`. */
	public readonly subscribe = (listener: () => void): (() => void) => {
		this.#listeners.add(listener);
		return () => {
			this.#listeners.delete(listener);
		};
	};

	public readonly getSnapshot = (): T => this.#value;
}
