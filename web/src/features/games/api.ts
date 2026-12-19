import { type ListSearch, toListQuery } from "@/components/data";
import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";

export type Game = components["schemas"]["GameView"];
export type GameList = components["schemas"]["ListPage_GameView"];
export type CreateGame = components["schemas"]["CreateGame"];
export type GameVersion = components["schemas"]["VersionView"];
export type GameFile = components["schemas"]["FileView"];
export type VersionCheck = components["schemas"]["CheckView"];
export type VersionCheckSetup = components["schemas"]["CheckSetup"];
export type SteamCheck = components["schemas"]["SteamCheckView"];
export type VersionCheckReport = components["schemas"]["CheckReport"];

export interface UploadInput {
	version: string;
	notes: string;
	makeCurrent: boolean;
	file: File;
}

const CSRF_HEADER = "x-gw-csrf";

/** The `filter[...]` keys `GET /api/v1/games` accepts. */
const LIST_FILTERS = ["source", "os", "has_servers"] as const;

/** Calls behind the games catalogue pages. */
export class GamesApi {
	/** Only list parameters and the filters the endpoint lists reach the server; it rejects other keys. */
	public async list(search: ListSearch): Promise<GameList> {
		return unwrap(await api.GET("/api/v1/games", { params: { query: toListQuery(search, LIST_FILTERS) as never } }));
	}

	public async get(id: string): Promise<Game> {
		return unwrap(await api.GET("/api/v1/games/{id}", { params: { path: { id } } }));
	}

	public async create(body: CreateGame): Promise<Game> {
		return unwrap(await api.POST("/api/v1/games", { body }));
	}

	public async remove(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/games/{id}", { params: { path: { id } } }));
	}

	public async versions(id: string): Promise<GameVersion[]> {
		return unwrap(await api.GET("/api/v1/games/{id}/versions", { params: { path: { id } } }));
	}

	public async exportGame(id: string): Promise<{ filename: string; document: unknown }> {
		const document = unwrap(await api.GET("/api/v1/games/{id}/export", { params: { path: { id } } }));
		return { filename: `${document.game.slug}.gameweaver-game.json`, document };
	}

	public async checkSteam(id: string): Promise<SteamCheck> {
		return unwrap(await api.POST("/api/v1/catalogue/steam/check/{game_id}", { params: { path: { game_id: id } } }));
	}

	public async syncSteam(): Promise<void> {
		unwrap(await api.POST("/api/v1/catalogue/steam/sync"));
	}

	//#region Version files
	public async files(id: string): Promise<GameFile[]> {
		return unwrap(await api.GET("/api/v1/games/{id}/files", { params: { path: { id } } }));
	}

	public async patchFile(id: string, fileId: string, body: { version?: string; notes?: string; current?: boolean }): Promise<GameFile> {
		return unwrap(await api.PATCH("/api/v1/games/{id}/files/{file_id}", { params: { path: { id, file_id: fileId } }, body }));
	}

	public async deleteFile(id: string, fileId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/games/{id}/files/{file_id}", { params: { path: { id, file_id: fileId } } }));
	}

	/**
	 * Uploads a version file as multipart form data. Text fields go before the file, as the endpoint streams the body.
	 * `fetch` cannot report upload progress, so this uses `XMLHttpRequest`.
	 */
	public upload(id: string, input: UploadInput, onProgress: (fraction: number) => void): Promise<GameFile> {
		return new Promise((resolve, reject) => {
			const form = new FormData();
			form.append("version", input.version);
			form.append("notes", input.notes);
			form.append("make_current", input.makeCurrent ? "true" : "false");
			form.append("file", input.file, input.file.name);
			const request = new XMLHttpRequest();
			request.open("POST", `/api/v1/games/${encodeURIComponent(id)}/files`);
			request.withCredentials = true;
			request.setRequestHeader(CSRF_HEADER, "1");
			request.upload.onprogress = (event) => {
				if (event.lengthComputable && event.total > 0) {
					onProgress(event.loaded / event.total);
				}
			};
			request.onerror = () => reject(new ApiError(0, "network", "The upload could not reach the server", ""));
			request.onload = () => {
				let body: unknown = null;
				try {
					body = JSON.parse(request.responseText);
				} catch {
					body = null;
				}
				const requestId = request.getResponseHeader("x-request-id") ?? "";
				if (request.status >= 200 && request.status < 300) {
					resolve(body as GameFile);
				} else if (ApiError.isBody(body)) {
					reject(new ApiError(request.status, body.code, body.message, body.request_id || requestId));
				} else {
					reject(new ApiError(request.status, "unknown", `The server answered with HTTP ${request.status}`, requestId));
				}
			};
			request.send(form);
		});
	}
	//#endregion

	//#region Version check
	public async versionCheck(id: string): Promise<VersionCheck | null> {
		const result = await api.GET("/api/v1/games/{id}/version-check", { params: { path: { id } } });
		if (result.response.status === 404) {
			return null;
		}
		return unwrap(result);
	}

	public async saveVersionCheck(id: string, body: VersionCheckSetup): Promise<VersionCheck> {
		return unwrap(await api.PUT("/api/v1/games/{id}/version-check", { params: { path: { id } }, body }));
	}

	public async testVersionCheck(id: string, body: VersionCheckSetup): Promise<VersionCheckReport> {
		return unwrap(await api.POST("/api/v1/games/{id}/version-check/test", { params: { path: { id } }, body }));
	}
	//#endregion
}

export const gamesApi = new GamesApi();
