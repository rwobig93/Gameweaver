import { type ListSearch, toListQuery } from "@/components/data";
import type { GameArtKind } from "@/components/ui";
import { api, apiTransport, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";

/** Where a text of a game comes from: a store, the entry the game follows, or somebody who wrote it here. */
export type TextOrigin = "steam" | "catalog" | "edited";
export type TextOrigins = Record<"description" | "developers" | "publishers" | "genres", TextOrigin | null>;
/** `text_origins` is not in the generated schema yet. */
export type Game = components["schemas"]["GameView"] & { text_origins?: TextOrigins | null };
export type GameList = components["schemas"]["ListPage_GameView"];
export type CreateGame = components["schemas"]["CreateGame"];
export type GameChanges = components["schemas"]["PatchGame"];
export type SavedGame = components["schemas"]["SavedGame"] & Pick<Game, "text_origins">;
export type ImageWarning = components["schemas"]["ImageWarning"];
export type GameImage = components["schemas"]["GameImageView"];
export type GameVersion = components["schemas"]["VersionView"];
export type GameFile = components["schemas"]["FileView"];
export type VersionCheck = components["schemas"]["CheckView"];
export type VersionCheckSetup = components["schemas"]["CheckSetup"];
export type SteamCheck = components["schemas"]["SteamCheckView"];
export type VersionCheckReport = components["schemas"]["CheckReport"];

export interface UploadInput {
	version: string;
	notes: string;
	/** Hosts the file is for; empty for all. */
	os: "" | "windows" | "linux";
	makeCurrent: boolean;
	file: File;
}

/** The `filter[...]` keys `GET /api/v1/games` accepts. */
const LIST_FILTERS = ["source", "os", "has_servers"] as const;

/** Calls behind the games catalog pages. */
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

	/** Changes the given fields of a game; the others stay. */
	public async patch(id: string, body: GameChanges): Promise<SavedGame> {
		return unwrap(await api.PATCH("/api/v1/games/{id}", { params: { path: { id } }, body }));
	}

	//#region Images
	/** Stores the file as the game's image of that kind; it replaces a link of the same kind. */
	public async uploadImage(id: string, kind: GameArtKind, file: File): Promise<Game> {
		const form = new FormData();
		form.append("file", file, file.name);
		return unwrap(await api.PUT("/api/v1/games/{id}/images/{kind}", { params: { path: { id, kind } }, body: { file: "" }, bodySerializer: () => form }));
	}

	/** Removes the game's own file or link of that kind, so the Steam image or the default one shows again. */
	public async resetImage(id: string, kind: GameArtKind): Promise<Game> {
		return unwrap(await api.DELETE("/api/v1/games/{id}/images/{kind}", { params: { path: { id, kind } } }));
	}
	//#endregion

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
		return unwrap(await api.POST("/api/v1/catalog/steam/check/{game_id}", { params: { path: { game_id: id } } }));
	}

	/** Starts the Steam sync and answers with the id of its run. */
	public async syncSteam(): Promise<string> {
		return unwrap(await api.POST("/api/v1/catalog/steam/sync")).run_id;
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
	 * It goes through the shared transport, so a lapsed session or a step-up prompt is handled like for any other call.
	 */
	public async upload(id: string, input: UploadInput, onProgress: (fraction: number) => void): Promise<GameFile> {
		const makeForm = (): FormData => {
			const form = new FormData();
			form.append("version", input.version);
			form.append("notes", input.notes);
			form.append("os", input.os);
			form.append("make_current", input.makeCurrent ? "true" : "false");
			form.append("file", input.file, input.file.name);
			return form;
		};
		const response = await apiTransport.upload(`/api/v1/games/${encodeURIComponent(id)}/files`, makeForm, onProgress);
		if (!response.ok) {
			throw await ApiError.fromResponse(response);
		}
		return (await response.json()) as GameFile;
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
