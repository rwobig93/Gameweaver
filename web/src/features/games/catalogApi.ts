import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";
import type { Game } from "./api";

type Schemas = components["schemas"];

/** `removed` and the route of `addAll` are not in the generated schema yet. */
export type CatalogEntry = Schemas["BuiltinView"] & { removed?: boolean };
export type CatalogStatus = Schemas["CatalogStatusView"];
export type CatalogUpdate = Schemas["CatalogUpdateView"];
export type CatalogLink = Schemas["CatalogLinkView"];

export const CATALOG_JOB = "catalog.sync";

/** Calls behind the game catalog: its games, its state, waiting updates and the link of a game. */
export class CatalogApi {
	public async entries(): Promise<CatalogEntry[]> {
		return unwrap(await api.GET("/api/v1/catalog/builtins"));
	}

	public async add(entryId: string): Promise<Game> {
		return unwrap(await api.POST("/api/v1/catalog/builtins/{id}", { params: { path: { id: entryId } } }));
	}

	/** Starts the run that adds every missing game and answers with its id. */
	public async addAll(includeRemoved: boolean): Promise<string> {
		const path = "/api/v1/catalog/builtins/add-all" as "/api/v1/catalog/steam/sync";
		const started = unwrap(await api.POST(path, { body: { include_removed: includeRemoved } as never }));
		return started.run_id;
	}

	public async status(): Promise<CatalogStatus> {
		return unwrap(await api.GET("/api/v1/catalog/status"));
	}

	public async updates(): Promise<CatalogUpdate[]> {
		return unwrap(await api.GET("/api/v1/catalog/updates"));
	}

	public async accept(gameId: string, digest: string): Promise<void> {
		unwrap(await api.POST("/api/v1/games/{id}/catalog-update", { params: { path: { id: gameId } }, body: { digest } }));
	}

	public async linkPreview(gameId: string): Promise<CatalogLink> {
		return unwrap(await api.GET("/api/v1/games/{id}/catalog-link/preview", { params: { path: { id: gameId } } }));
	}

	public async link(gameId: string, preview: Pick<CatalogLink, "entry_id" | "default_version">): Promise<CatalogLink> {
		const body = { entry_id: preview.entry_id, default_version: preview.default_version };
		return unwrap(await api.POST("/api/v1/games/{id}/catalog-link", { params: { path: { id: gameId } }, body }));
	}

	public async unlink(gameId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/games/{id}/catalog-link", { params: { path: { id: gameId } } }));
	}
}

export const catalogApi = new CatalogApi();
