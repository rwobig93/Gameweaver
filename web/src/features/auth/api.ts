import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";

export type SignedIn = components["schemas"]["SignedIn"];
export type LoginBody = components["schemas"]["LoginRequest"];
export type SetupBody = components["schemas"]["SetupRequest"];

const SSO_ONLY_CODE = "sso_only";

/** Calls behind the sign-in and first-run pages. */
export class AuthApi {
	// #region Setup
	/** Whether the server still waits for its first admin; never served from the cache so a finished setup is seen at once. */
	public isSetupRequired(): Promise<boolean> {
		return queryClient.fetchQuery({
			queryKey: queryKeys.auth.setup(),
			queryFn: async () => unwrap(await api.GET("/api/v1/setup")).required,
			staleTime: 0,
			retry: false,
		});
	}

	public async completeSetup(body: SetupBody): Promise<SignedIn> {
		const signedIn = unwrap(await api.POST("/api/v1/setup", { body }));
		queryClient.removeQueries({ queryKey: queryKeys.auth.setup() });
		return signedIn;
	}
	// #endregion

	// #region Sign-in
	public async login(body: LoginBody): Promise<SignedIn> {
		return unwrap(await api.POST("/api/v1/auth/login", { body }));
	}
	// #endregion
}

export const authApi = new AuthApi();

/** The text shown for a failed sign-in; wrong user and wrong password read the same so accounts cannot be probed. */
export function loginErrorMessage(error: unknown): string {
	if (error instanceof ApiError) {
		if (error.status === 429) {
			return "Too many attempts. Wait a moment and try again.";
		}
		if (error.code === SSO_ONLY_CODE) {
			return "Password sign-in is turned off. Sign in with an identity provider.";
		}
		return "Sign-in failed. Check your username and password.";
	}
	return "Could not reach the server. Try again.";
}

/** The text shown for a failed setup; the server's validation and token messages are safe to show. */
export function setupErrorMessage(error: unknown): string {
	if (error instanceof ApiError) {
		if (error.status === 429) {
			return "Too many attempts. Wait a moment and try again.";
		}
		return error.message;
	}
	return "Could not reach the server. Try again.";
}
