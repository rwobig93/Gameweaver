import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type Preferences = components["schemas"]["PreferencesView"];
export type ProfilePatch = components["schemas"]["ProfilePatch"];
export type AccountProfileView = components["schemas"]["AccountProfileView"];
export type PreferencesPatch = components["schemas"]["PreferencesPatch"];
export type ApiCustomTheme = components["schemas"]["CustomTheme"];
export type SessionEntry = components["schemas"]["SessionEntry"];
export type TokenView = components["schemas"]["TokenView"];
export type CreatedToken = components["schemas"]["CreatedToken"];
export type NewToken = components["schemas"]["NewToken"];
export type LinkedIdentity = components["schemas"]["IdentityView"];
export type MfaStatus = components["schemas"]["StatusView"];

/** Calls behind the account pages. */
export class AccountApi {
	// #region Preferences
	public async preferences(): Promise<Preferences> {
		return AccountApi.#checked(unwrap(await api.GET("/api/v1/me/preferences")));
	}

	public async patchPreferences(body: PreferencesPatch): Promise<Preferences> {
		return AccountApi.#checked(unwrap(await api.PATCH("/api/v1/me/preferences", { body })));
	}

	/** Refuses a body that is not a preferences document, so a proxy error page cannot reach the theme. */
	static #checked(value: Preferences): Preferences {
		if (typeof value !== "object" || value === null || !Array.isArray(value.custom_themes)) {
			throw new Error("The server sent unexpected preferences");
		}
		return value;
	}
	// #endregion

	// #region Profile
	/** Changes the display name; the server trims it and checks its length and characters. */
	public async patchProfile(body: ProfilePatch): Promise<AccountProfileView> {
		return unwrap(await api.PATCH("/api/v1/me/profile", { body }));
	}
	// #endregion

	// #region Avatar
	/** Uploads the picture as one `file` field; the server re-encodes it and answers with the new validator. */
	public async uploadAvatar(file: File): Promise<Preferences> {
		const form = new FormData();
		form.append("file", file, file.name);
		return unwrap(await api.PUT("/api/v1/me/avatar", { body: { file: "" }, bodySerializer: () => form }));
	}

	public async removeAvatar(): Promise<void> {
		unwrap(await api.DELETE("/api/v1/me/avatar"));
	}
	// #endregion

	// #region Sessions
	public async sessions(): Promise<SessionEntry[]> {
		return unwrap(await api.GET("/api/v1/me/sessions"));
	}

	public async revokeSession(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/me/sessions/{id}", { params: { path: { id } } }));
	}

	/** Ends every session of the account, including this one. */
	public async logOutEverywhere(): Promise<void> {
		unwrap(await api.DELETE("/api/v1/sessions"));
	}
	// #endregion

	// #region Password and second factor
	public async changePassword(current: string, next: string): Promise<void> {
		unwrap(await api.POST("/api/v1/me/password", { body: { current_password: current, new_password: next } }));
	}

	public async mfaStatus(): Promise<MfaStatus> {
		return unwrap(await api.GET("/api/v1/me/mfa"));
	}

	/** Turns the second factor off; send either a code from the app or one recovery code. */
	public async disableMfa(proof: { code: string } | { recovery_code: string }): Promise<void> {
		unwrap(await api.POST("/api/v1/me/mfa/disable", { body: proof }));
	}
	// #endregion

	// #region Tokens
	public async tokens(): Promise<TokenView[]> {
		return unwrap(await api.GET("/api/v1/me/tokens"));
	}

	public async createToken(body: NewToken): Promise<CreatedToken> {
		return unwrap(await api.POST("/api/v1/me/tokens", { body }));
	}

	public async revokeToken(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/me/tokens/{id}", { params: { path: { id } } }));
	}
	// #endregion

	// #region Linked identities
	public async identities(): Promise<LinkedIdentity[]> {
		return unwrap(await api.GET("/api/v1/me/identities"));
	}

	public async unlinkIdentity(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/me/identities/{id}", { params: { path: { id } } }));
	}

	/** Where to send the browser to link `provider`; the landing page returns to `returnTo`. */
	public async linkIdentity(provider: string, returnTo: string): Promise<string> {
		return unwrap(await api.POST("/api/v1/me/identities/{provider}/link", { params: { path: { provider }, query: { return_to: returnTo } } })).redirect_url;
	}
	// #endregion
}

export const accountApi = new AccountApi();

/** Where an account's avatar is served; the validator makes a new upload replace cached copies. */
export function avatarUrl(userId: string, etag: string | null): string {
	const base = `/api/v1/users/${encodeURIComponent(userId)}/avatar`;
	return etag ? `${base}?v=${encodeURIComponent(etag)}` : base;
}
