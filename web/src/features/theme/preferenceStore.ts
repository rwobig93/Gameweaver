/** Typed localStorage entry that tolerates missing storage and rejects values the validator does not accept. */
export class PreferenceStore<T extends string> {
	readonly #key: string;
	readonly #isValid: (value: unknown) => value is T;

	public constructor(key: string, isValid: (value: unknown) => value is T) {
		this.#key = key;
		this.#isValid = isValid;
	}

	public read(): T | null {
		try {
			const value = window.localStorage.getItem(this.#key);
			return this.#isValid(value) ? value : null;
		} catch {
			return null;
		}
	}

	public write(value: T | null): void {
		try {
			if (value === null) {
				window.localStorage.removeItem(this.#key);
			} else {
				window.localStorage.setItem(this.#key, value);
			}
		} catch {
			// Storage can be unavailable (private mode, policy); the preference then lasts for the session only
		}
	}
}
