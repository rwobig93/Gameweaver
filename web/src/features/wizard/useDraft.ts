import { useMemo } from "react";
import { type Persisted, persistedSchema, type StepId, type WizardValues } from "./schema";

const PREFIX = "gw.create-server.draft.";

/** The wizard draft in `sessionStorage`, one per user. Passwords are never written. */
export class DraftStore {
	readonly #key: string;
	readonly #storage: Storage | null;

	public constructor(userId: string, storage: Storage | null = DraftStore.browserStorage()) {
		this.#key = `${PREFIX}${userId}`;
		this.#storage = storage;
	}

	private static browserStorage(): Storage | null {
		try {
			return window.sessionStorage;
		} catch {
			return null;
		}
	}

	/** The saved draft, or `null` when there is none or it is not a draft this version wrote. */
	public load(): Persisted | null {
		try {
			const text = this.#storage?.getItem(this.#key);
			if (!text) {
				return null;
			}
			const parsed = persistedSchema.safeParse(JSON.parse(text));
			return parsed.success ? parsed.data : null;
		} catch {
			return null;
		}
	}

	public save(step: StepId, values: WizardValues): void {
		const { password: _password, adminPassword: _admin, rconPassword: _rcon, gameToken: _token, ...rest } = values;
		try {
			this.#storage?.setItem(this.#key, JSON.stringify({ step, values: rest }));
		} catch {
			// A full or blocked store only costs the restore after a refresh.
		}
	}

	public clear(): void {
		try {
			this.#storage?.removeItem(this.#key);
		} catch {
			// Nothing to clear when storage is blocked.
		}
	}
}

/** A draft store for `userId` that stays the same between renders. */
export function useDraft(userId: string): DraftStore {
	return useMemo(() => new DraftStore(userId), [userId]);
}
