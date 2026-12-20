import { type ListSearch, toListQuery } from "@/components/data";
import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type UserSummary = components["schemas"]["UserSummary"];
export type UserDetail = components["schemas"]["UserDetail"];
export type UserList = components["schemas"]["ListPage_UserSummary"];
export type RoleView = components["schemas"]["RoleView"];
export type InvitationView = components["schemas"]["InvitationView"];
export type ServiceAccountView = components["schemas"]["ServiceAccountView"];
export type TokenView = components["schemas"]["TokenView"];
export type CreatedToken = components["schemas"]["CreatedToken"];
export type NewToken = components["schemas"]["NewToken"];
export type ResetLink = components["schemas"]["ResetLinkView"];

const PAGE_SIZE = 200;

/** Calls behind the users admin pages. Every account listing goes through `list`, which other pages can reuse. */
export class UsersApi {
	public async list(search: ListSearch): Promise<UserList> {
		return unwrap(await api.GET("/api/v1/users", { params: { query: toListQuery(search) as never } }));
	}

	/** Up to 200 accounts matching `filters`, for pickers. */
	public async find(filters: { q?: string; kind?: "user" | "service"; role?: string } = {}): Promise<UserSummary[]> {
		const query: Record<string, string | number> = { sort: "username", dir: "asc", per_page: PAGE_SIZE };
		if (filters.q) {
			query.q = filters.q;
		}
		if (filters.kind) {
			query["filter[kind]"] = filters.kind;
		}
		if (filters.role) {
			query["filter[role]"] = filters.role;
		}
		return unwrap(await api.GET("/api/v1/users", { params: { query: query as never } })).items;
	}

	public async get(id: string): Promise<UserDetail> {
		return unwrap(await api.GET("/api/v1/users/{id}", { params: { path: { id } } }));
	}

	public async roles(): Promise<RoleView[]> {
		return unwrap(await api.GET("/api/v1/roles"));
	}

	public async assignRole(id: string, roleId: string): Promise<void> {
		unwrap(await api.PUT("/api/v1/users/{id}/roles/{role_id}", { params: { path: { id, role_id: roleId } } }));
	}

	public async unassignRole(id: string, roleId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/users/{id}/roles/{role_id}", { params: { path: { id, role_id: roleId } } }));
	}

	public async setDisabled(id: string, disabled: boolean): Promise<void> {
		const path = disabled ? "/api/v1/users/{id}/disable" : "/api/v1/users/{id}/enable";
		unwrap(await api.POST(path, { params: { path: { id } } }));
	}

	/** Issues a one-time link and signs the account out everywhere. */
	public async issueResetLink(id: string): Promise<ResetLink> {
		return unwrap(await api.POST("/api/v1/users/{id}/password-reset", { params: { path: { id } } }));
	}

	/** Asks the server to email the account its own reset link; answers the same whether or not an email goes out. */
	public async emailResetLink(email: string): Promise<void> {
		unwrap(await api.POST("/api/v1/auth/forgot", { body: { email } }));
	}

	public async resetMfa(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/users/{id}/mfa", { params: { path: { id } } }));
	}

	public async invitations(): Promise<InvitationView[]> {
		return unwrap(await api.GET("/api/v1/invitations"));
	}

	public async invite(email: string, roles: string[]): Promise<InvitationView> {
		return unwrap(await api.POST("/api/v1/invitations", { body: { email, roles } }));
	}

	public async resendInvitation(id: string): Promise<InvitationView> {
		return unwrap(await api.POST("/api/v1/invitations/{id}/resend", { params: { path: { id } } }));
	}

	public async revokeInvitation(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/invitations/{id}", { params: { path: { id } } }));
	}

	public async createServiceAccount(username: string, displayName: string): Promise<ServiceAccountView> {
		return unwrap(await api.POST("/api/v1/service-accounts", { body: { username, display_name: displayName || null } }));
	}

	public async tokens(id: string): Promise<TokenView[]> {
		return unwrap(await api.GET("/api/v1/service-accounts/{id}/tokens", { params: { path: { id } } }));
	}

	public async mintToken(id: string, body: NewToken): Promise<CreatedToken> {
		return unwrap(await api.POST("/api/v1/service-accounts/{id}/tokens", { params: { path: { id } }, body }));
	}

	public async revokeToken(id: string, tokenId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/service-accounts/{id}/tokens/{token_id}", { params: { path: { id, token_id: tokenId } } }));
	}
}

export const usersApi = new UsersApi();
