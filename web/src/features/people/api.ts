import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type PersonMatch = components["schemas"]["UserMatch"];

/** Shortest text the server searches for. */
export const MIN_LOOKUP_CHARS = 2;

/** Account lookup for the dialogs that share or hand over something; it needs no permission to list every account. */
export class PeopleApi {
	/** Active accounts whose display name contains `text`; the server returns at most ten and only ids and names. */
	public async lookup(text: string): Promise<PersonMatch[]> {
		return unwrap(await api.GET("/api/v1/users/lookup", { params: { query: { q: text } } }));
	}
}

export const peopleApi = new PeopleApi();
