import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type WatchState = components["schemas"]["WatchView"];
export type WatchKind = "servers" | "hosts";

/** Calls behind the Watch toggles of a server and a host. */
export class WatchApi {
	public async get(kind: WatchKind, id: string): Promise<WatchState> {
		const params = { params: { path: { id } } };
		return unwrap(kind === "servers" ? await api.GET("/api/v1/servers/{id}/watch", params) : await api.GET("/api/v1/hosts/{id}/watch", params));
	}

	public async set(kind: WatchKind, id: string, watching: boolean): Promise<WatchState> {
		const params = { params: { path: { id } } };
		if (kind === "servers") {
			return unwrap(watching ? await api.PUT("/api/v1/servers/{id}/watch", params) : await api.DELETE("/api/v1/servers/{id}/watch", params));
		}
		return unwrap(watching ? await api.PUT("/api/v1/hosts/{id}/watch", params) : await api.DELETE("/api/v1/hosts/{id}/watch", params));
	}
}

export const watchApi = new WatchApi();
