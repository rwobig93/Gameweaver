import type { ListSearch } from "@/components/data";
import { serversApi } from "@/features/servers/api";
import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

type Schemas = components["schemas"];

export type DiscoveryOverview = Schemas["DiscoveryOverview"];
export type DiscoveryReport = Schemas["ReportView"];
export type DiscoveryDiff = Schemas["DiscoveryDiff"];
export type ExecutableSuggestion = Schemas["ExecutableView"];
export type ConfigSuggestion = Schemas["ConfigView"];

export interface LaunchPick {
	path: string;
	key: string;
	args: string[];
}

export interface ConfigPick {
	path: string;
	key: string;
	content: string;
}

export interface Picks {
	launch: LaunchPick | null;
	configs: ConfigPick[];
	/** A found program to start in place of one the step names and the folder does not have. */
	program?: { step: string; path: string };
}

const SERVER_PAGE = 200;

function body(picks: Picks, expectedVersion?: number) {
	return {
		...(picks.launch ? { launch: picks.launch } : {}),
		configs: picks.configs,
		...(picks.program ? { program: picks.program } : {}),
		...(expectedVersion === undefined ? {} : { expected_version: expectedVersion }),
	};
}

/** Calls behind the install discovery review of a game's default profile. */
export class DiscoveryApi {
	public async overview(gameId: string): Promise<DiscoveryOverview> {
		return unwrap(await api.GET("/api/v1/games/{id}/discovery", { params: { path: { id: gameId } } }));
	}

	/** Queues a scan of an installed server; the result appears as a pending report. */
	public async scan(gameId: string, serverId: string): Promise<void> {
		unwrap(await api.POST("/api/v1/games/{id}/discovery/scan", { params: { path: { id: gameId } }, body: { server_id: serverId } }));
	}

	public async preview(gameId: string, reportId: string, picks: Picks): Promise<DiscoveryDiff> {
		return unwrap(
			await api.POST("/api/v1/games/{id}/discovery/{report_id}/preview", {
				params: { path: { id: gameId, report_id: reportId } },
				body: body(picks) as never,
			}),
		);
	}

	/** Adds the picks to the profile the preview named as it was at `profileVersion`; a stale version answers `version_conflict`. */
	public async accept(gameId: string, reportId: string, picks: Picks, profileVersion: number): Promise<void> {
		unwrap(
			await api.POST("/api/v1/games/{id}/discovery/{report_id}/accept", {
				params: { path: { id: gameId, report_id: reportId } },
				body: body(picks, profileVersion) as never,
			}),
		);
	}

	public async dismiss(gameId: string, reportId: string): Promise<void> {
		unwrap(await api.POST("/api/v1/games/{id}/discovery/{report_id}/dismiss", { params: { path: { id: gameId, report_id: reportId } } }));
	}

	/** The servers of the game, for choosing which one to scan. */
	public async servers(gameId: string): Promise<{ id: string; name: string }[]> {
		const search = { q: "", sort: "name", dir: "asc", page: 1, per_page: SERVER_PAGE, game_id: gameId } as unknown as ListSearch;
		const page = await serversApi.list(search);
		return page.items.map((server) => ({ id: server.id, name: server.name }));
	}
}

export const discoveryApi = new DiscoveryApi();
