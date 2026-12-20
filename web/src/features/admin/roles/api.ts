import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type RoleView = components["schemas"]["RoleView"];
export type NewRole = components["schemas"]["NewRole"];
export type RolePatch = components["schemas"]["RolePatch"];
export type PermissionCatalog = components["schemas"]["Catalog"];
export type CatalogVerb = PermissionCatalog["verbs"][number];

/** Calls behind the roles pages. */
export class RolesApi {
	public async list(): Promise<RoleView[]> {
		return unwrap(await api.GET("/api/v1/roles"));
	}

	public async get(id: string): Promise<RoleView> {
		return unwrap(await api.GET("/api/v1/roles/{id}", { params: { path: { id } } }));
	}

	public async catalog(): Promise<PermissionCatalog> {
		return unwrap(await api.GET("/api/v1/permissions/catalog"));
	}

	public async create(body: NewRole): Promise<RoleView> {
		return unwrap(await api.POST("/api/v1/roles", { body }));
	}

	public async update(id: string, body: RolePatch): Promise<RoleView> {
		return unwrap(await api.PATCH("/api/v1/roles/{id}", { params: { path: { id } }, body }));
	}

	public async remove(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/roles/{id}", { params: { path: { id } } }));
	}
}

export const rolesApi = new RolesApi();
