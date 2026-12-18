import type { components } from "@/lib/api/gen/schema";

export type Session = components["schemas"]["SessionResponse"];

const SESSION_URL = "/api/v1/session";
const LOGOUT_URL = "/api/v1/auth/logout";
const FRESH_MS = 30_000;

/** Loads the signed-in session and keeps it for a short time so navigation does not refetch it every time. */
export class SessionClient {
	#cached: Session | null = null;
	#loadedAt = 0;
	#inflight: Promise<Session | null> | null = null;

	/** Resolves to `null` when nobody is signed in. */
	public async load(): Promise<Session | null> {
		if (this.#cached && Date.now() - this.#loadedAt < FRESH_MS) {
			return this.#cached;
		}
		this.#inflight ??= this._fetch().finally(() => {
			this.#inflight = null;
		});
		return this.#inflight;
	}

	public invalidate(): void {
		this.#cached = null;
		this.#loadedAt = 0;
	}

	public async logout(session: Session): Promise<void> {
		await fetch(LOGOUT_URL, { method: "POST", credentials: "same-origin", headers: { [session.csrf.header]: session.csrf.value } });
		this.invalidate();
	}

	private async _fetch(): Promise<Session | null> {
		const response = await fetch(SESSION_URL, { credentials: "same-origin", headers: { accept: "application/json" } });
		if (response.status === 401) {
			this.invalidate();
			return null;
		}
		if (!response.ok) {
			throw new Error(`Could not load the session (HTTP ${response.status})`);
		}
		this.#cached = (await response.json()) as Session;
		this.#loadedAt = Date.now();
		return this.#cached;
	}
}

export const sessionClient = new SessionClient();
