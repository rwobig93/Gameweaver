import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type Role = components["schemas"]["RoleView"];

/** Roles, for the grant form's role list. */
export class GrantsApi {
	public async roles(): Promise<Role[]> {
		return unwrap(await api.GET("/api/v1/roles"));
	}
}

export const grantsApi = new GrantsApi();
