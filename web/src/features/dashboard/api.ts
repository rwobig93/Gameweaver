import { allGames } from "@/lib/api/allGames";
import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";

export type ServerItem = components["schemas"]["ListPage_ServerView"]["items"][number];
export type HostItem = components["schemas"]["ListPage_HostSummary"]["items"][number];
export type GameItem = components["schemas"]["ListPage_GameView"]["items"][number];

export type ServerAction = "start" | "stop" | "restart";
export type ServerScope = "favorites" | "owned";

export type DashboardSummary = components["schemas"]["DashboardSummary"];
export type AttentionItem = components["schemas"]["AttentionItem"];

/** The newest values of a host's live sample, as the browser topic delivers them. */
export interface HostLoad {
	cpuPercent: number;
	memoryUsedBytes: number;
	memoryTotalBytes: number;
}

const PAGE_SIZE = 200;

/** Calls behind the dashboard. */
export class DashboardApi {
	public async summary(): Promise<DashboardSummary> {
		return unwrap(await api.GET("/api/v1/dashboard/summary"));
	}

	public async servers(scope: ServerScope): Promise<ServerItem[]> {
		const query = { sort: "name", dir: "asc", per_page: PAGE_SIZE, [scope === "favorites" ? "filter[favorite]" : "filter[owned]"]: "true" };
		return unwrap(await api.GET("/api/v1/servers", { params: { query: query as never } })).items;
	}

	public async hosts(): Promise<HostItem[]> {
		return unwrap(await api.GET("/api/v1/hosts", { params: { query: { sort: "name", dir: "asc", per_page: PAGE_SIZE } } })).items;
	}

	/** Names and art; people without the permission to list games get none and cards show the default picture. */
	public async games(): Promise<GameItem[]> {
		try {
			return await allGames();
		} catch (error) {
			if (error instanceof ApiError) {
				return [];
			}
			throw error;
		}
	}

	public async hostLoad(id: string): Promise<HostLoad | null> {
		const detail = unwrap(await api.GET("/api/v1/hosts/{id}", { params: { path: { id } } }));
		const metrics = detail.metrics;
		return metrics ? { cpuPercent: metrics.cpu_percent, memoryUsedBytes: metrics.memory_used_bytes, memoryTotalBytes: metrics.memory_total_bytes } : null;
	}

	public async act(id: string, action: ServerAction): Promise<void> {
		const params = { params: { path: { id } } };
		const result =
			action === "start"
				? await api.POST("/api/v1/servers/{id}/start", params)
				: action === "stop"
					? await api.POST("/api/v1/servers/{id}/stop", params)
					: await api.POST("/api/v1/servers/{id}/restart", params);
		unwrap(result);
	}
}

export const dashboardApi = new DashboardApi();
