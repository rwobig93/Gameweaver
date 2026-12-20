import type { ThemePersistPatch } from "@/features/theme";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { type AccountApi, accountApi, type PreferencesPatch } from "./api";

const DEBOUNCE_MS = 400;

/** What the browser saves on its own: the look, and whether the navigation is expanded. */
export type PersistPatch = ThemePersistPatch & { drawer_open?: boolean };

/**
 * Saves appearance changes made on this device to the account. Changes made in quick succession go out as one request.
 * Nothing is sent until the signed-in shell has switched it on, so sign-in pages never call the API.
 */
export class PreferenceSync {
	readonly #api: AccountApi;
	#enabled = false;
	#pending: PreferencesPatch = {};
	#timer: ReturnType<typeof setTimeout> | null = null;

	public constructor(client: AccountApi) {
		this.#api = client;
	}

	public enable(enabled: boolean): void {
		this.#enabled = enabled;
		if (!enabled) {
			this.#clear();
		}
	}

	public readonly persist = (patch: PersistPatch): void => {
		if (!this.#enabled) {
			return;
		}
		this.#pending = { ...this.#pending, ...patch };
		if (this.#timer === null) {
			this.#timer = setTimeout(() => void this.flush(), DEBOUNCE_MS);
		}
	};

	/** Sends what is waiting now. A failure leaves the local choice in place; the next change tries again. */
	public async flush(): Promise<void> {
		const patch = this.#pending;
		this.#clear();
		if (!this.#enabled || Object.keys(patch).length === 0) {
			return;
		}
		try {
			queryClient.setQueryData(queryKeys.account.preferences(), await this.#api.patchPreferences(patch));
		} catch {
			// The choice still applies in this browser
		}
	}

	#clear(): void {
		if (this.#timer !== null) {
			clearTimeout(this.#timer);
		}
		this.#timer = null;
		this.#pending = {};
	}
}

export const preferenceSync = new PreferenceSync(accountApi);
