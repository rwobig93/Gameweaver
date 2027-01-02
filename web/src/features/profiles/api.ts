import { type ListSearch, toListQuery } from "@/components/data";
import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";
import type { Resolved } from "./definition";

export type Profile = components["schemas"]["ProfileView"];
export type ProfileSummary = components["schemas"]["ProfileSummary"] & { server_count: number };
export type ProfileList = Omit<components["schemas"]["ListPage_ProfileSummary"], "items"> & { items: ProfileSummary[] };
export type PortableReport = components["schemas"]["PortableReport"];
export type ImportEntry = components["schemas"]["ImportEntry"];

export interface ProfilePreview {
	resolved: Resolved;
	issues: components["schemas"]["IssueView"][];
	warnings: components["schemas"]["IssueView"][];
}

export interface ProfileChanges {
	name?: string;
	document?: unknown;
	reviewed?: boolean;
}

/** The `filter[...]` keys `GET /api/v1/profiles` accepts. */
const LIST_FILTERS = ["game_id", "kind", "in_use"] as const;

/** Calls behind the profile pages and the import and export dialogs. */
export class ProfilesApi {
	public async list(search: ListSearch): Promise<ProfileList> {
		return unwrap(await api.GET("/api/v1/profiles", { params: { query: toListQuery(search, LIST_FILTERS) as never } })) as ProfileList;
	}

	public async get(id: string): Promise<Profile> {
		return unwrap(await api.GET("/api/v1/profiles/{id}", { params: { path: { id } } }));
	}

	/** Creates a shared profile of `gameId` holding an empty overlay. */
	public async createShared(gameId: string, name: string): Promise<Profile> {
		const definition = { schema_version: 1, resources: [], launch: [] };
		return unwrap(await api.POST("/api/v1/profiles", { body: { game_id: gameId, name, kind: "shared", definition: definition as never } }));
	}

	/** Saves against the version that was read; a stale version answers `version_conflict`. */
	public async save(profile: Pick<Profile, "id" | "version">, changes: ProfileChanges): Promise<Profile> {
		return unwrap(
			await api.PATCH("/api/v1/profiles/{id}", {
				params: { path: { id: profile.id } },
				body: {
					expected_version: profile.version,
					...(changes.name === undefined ? {} : { name: changes.name }),
					...(changes.document === undefined ? {} : { definition: changes.document as never }),
					...(changes.reviewed ? { review_required: false } : {}),
				},
			}),
		);
	}

	public async remove(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/profiles/{id}", { params: { path: { id } } }));
	}

	public async clone(id: string, name?: string): Promise<Profile> {
		return unwrap(await api.POST("/api/v1/profiles/{id}/clone", { params: { path: { id } }, body: name ? { name } : {} }));
	}

	/** The game's default profile with `sharedProfileId` applied, with the layer that set each value. */
	public async preview(gameId: string, sharedProfileId: string | null): Promise<ProfilePreview> {
		const view = unwrap(await api.POST("/api/v1/profiles/preview", { body: { game_id: gameId, shared_profile_id: sharedProfileId } }));
		return { resolved: view.resolved as unknown as Resolved, issues: view.issues, warnings: view.warnings };
	}

	public async exportProfile(id: string): Promise<{ filename: string; document: unknown }> {
		const document = unwrap(await api.GET("/api/v1/profiles/{id}/export", { params: { path: { id } } }));
		return { filename: `profile-${id}.gameweaver-profile.json`, document };
	}

	/**
	 * Imports a profile, game or catalog document (JSON or gzip). The bytes go to the server as they are, which
	 * decides the kind and checks the size.
	 */
	public async importDocument(bytes: ArrayBuffer, dryRun: boolean): Promise<PortableReport> {
		return unwrap(
			await api.POST("/api/v1/portable/import", {
				params: { query: { dry_run: dryRun } },
				body: bytes as never,
				bodySerializer: (body: unknown) => body as ArrayBuffer,
				headers: { "content-type": "application/json" },
			}),
		);
	}
}

export const profilesApi = new ProfilesApi();
