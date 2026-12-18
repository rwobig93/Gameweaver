import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";

export type Session = components["schemas"]["SessionResponse"];

const FRESH_MS = 30_000;

/** Loads the signed-in session through the query cache so navigation does not refetch it every time. */
export class SessionClient {
	/** Resolves to `null` when nobody is signed in. */
	public async load(): Promise<Session | null> {
		try {
			return await queryClient.fetchQuery({
				queryKey: queryKeys.session.all(),
				queryFn: async () => unwrap(await api.GET("/api/v1/session")),
				staleTime: FRESH_MS,
				retry: false,
			});
		} catch (error) {
			if (error instanceof ApiError && error.status === 401) {
				this.invalidate();
				return null;
			}
			throw error;
		}
	}

	public invalidate(): void {
		queryClient.removeQueries({ queryKey: queryKeys.session.all() });
	}

	public async logout(): Promise<void> {
		try {
			unwrap(await api.POST("/api/v1/auth/logout"));
		} finally {
			this.invalidate();
		}
	}
}

export const sessionClient = new SessionClient();
