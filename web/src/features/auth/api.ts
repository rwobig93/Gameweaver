import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";

export type SetupStatus = components["schemas"]["SetupStatus"];
export type SignedIn = components["schemas"]["SignedIn"];
export type LoginBody = components["schemas"]["LoginRequest"];
export type SetupBody = components["schemas"]["SetupRequest"];

export type ProviderList = components["schemas"]["ProviderList"];
export type PublicProvider = components["schemas"]["PublicProvider"];
export type ProviderKind = components["schemas"]["ProviderKind"];
export type Enrollment = components["schemas"]["MfaEnrollmentView"];
export type MfaStatus = components["schemas"]["StatusView"];
export type LinkedIdentity = components["schemas"]["IdentityView"];
export type RegisterBody = components["schemas"]["RegisterRequest"];
export type AcceptInvitationBody = components["schemas"]["AcceptInvitationRequest"];

const SSO_ONLY_CODE = "sso_only";
export const REAUTH_REQUIRED_CODE = "reauth_required";

/** Calls behind the sign-in and first-run pages. */
export class AuthApi {
	// #region Setup
	/** Whether the server still waits for its first admin, and whether it works with the address of this page. */
	public async setupStatus(): Promise<SetupStatus> {
		return unwrap(await api.GET("/api/v1/setup", { params: { query: { origin: window.location.origin } } }));
	}

	/** Never served from the cache, so a finished setup is seen at once. */
	public isSetupRequired(): Promise<boolean> {
		return queryClient
			.fetchQuery({
				queryKey: queryKeys.auth.setup(),
				queryFn: () => this.setupStatus(),
				staleTime: 0,
				retry: false,
			})
			.then((status) => status.required);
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

	// #region Providers
	/** The enabled sign-in providers and whether the local form is hidden. */
	public providers(): Promise<ProviderList> {
		return queryClient.fetchQuery({
			queryKey: queryKeys.providers.all(),
			queryFn: async () => unwrap(await api.GET("/api/v1/auth/providers")),
			staleTime: 0,
			retry: false,
		});
	}

	/** Where to send the browser to confirm the signed-in account at its provider; `returnTo` is where the landing page goes afterward. */
	public async reauthRedirect(provider: string, returnTo: string): Promise<string> {
		const result = unwrap(await api.POST("/api/v1/auth/oidc/{provider}/reauth", { params: { path: { provider }, query: { return_to: returnTo } } }));
		return result.redirect_url;
	}
	// #endregion

	// #region Second factor
	public async mfaStatus(): Promise<MfaStatus> {
		return unwrap(await api.GET("/api/v1/me/mfa"));
	}

	/** Starts an enrollment; the password is the account's current one and is left out for accounts that only sign in through a provider. */
	public async beginEnrollment(password: string | null): Promise<Enrollment> {
		return unwrap(await api.POST("/api/v1/me/mfa/totp/begin", { body: password === null ? {} : { password } }));
	}

	/** Confirms the first code and returns the recovery codes, which the server shows once. */
	public async confirmEnrollment(code: string): Promise<string[]> {
		return unwrap(await api.POST("/api/v1/me/mfa/totp/confirm", { body: { code } })).recovery_codes;
	}

	public async identities(): Promise<LinkedIdentity[]> {
		return unwrap(await api.GET("/api/v1/me/identities"));
	}
	// #endregion

	// #region Account email
	public async forgotPassword(email: string): Promise<void> {
		unwrap(await api.POST("/api/v1/auth/forgot", { body: { email } }));
	}

	public async resetPassword(token: string, password: string): Promise<void> {
		unwrap(await api.POST("/api/v1/auth/reset", { body: { token, password } }));
	}

	public async register(body: RegisterBody): Promise<void> {
		unwrap(await api.POST("/api/v1/auth/register", { body }));
	}

	public async acceptInvitation(body: AcceptInvitationBody): Promise<void> {
		unwrap(await api.POST("/api/v1/invitations/accept", { body }));
	}

	public async verifyEmail(token: string): Promise<void> {
		unwrap(await api.POST("/api/v1/auth/verify-email", { body: { token } }));
	}
	// #endregion
}

export const authApi = new AuthApi();

/**
 * Whether a sign-in from this page cannot work: the server refuses changes from its address, or the session cookie is
 * for secure contexts only and this page is not one.
 */
export function blocksSignIn(status: SetupStatus, secureContext: boolean): boolean {
	return status.origin_allowed === false || (status.secure_cookie === true && !secureContext);
}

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

const SSO_FAILURES: Record<string, string> = {
	oidc_state_invalid: "The sign-in link expired or was already used. Start again.",
	session_mismatch: "Your session changed while you were away. Start again.",
	not_linked: "This account is not linked to a Gameweaver user. Sign in with your username and password, then link it from your account settings.",
	identity_in_use: "This provider account is already linked to another Gameweaver user.",
	account_disabled: "This account is disabled. Ask an administrator.",
	provider_denied: "The provider did not complete the sign-in. It was canceled or refused.",
	provider_unavailable: "The provider could not be reached. Try again in a moment.",
	token_rejected: "The provider's answer was not accepted. Try again, and ask an administrator if it keeps failing.",
	reauth_unsupported: "This provider cannot confirm a sign-in again. Sign out and sign in with it instead.",
	unknown_provider: "This provider is not available any more.",
	public_url_missing: "The server is not set up for provider sign-in yet. Ask an administrator.",
};

/** The text shown on the provider landing page for the `reason` the server put in the redirect; unknown reasons read generically. */
export function ssoFailureMessage(reason: string | undefined): string {
	return (reason ? SSO_FAILURES[reason] : undefined) ?? "Signing in with the provider did not work. Try again.";
}

/** The text shown for a failed account email form; the server's validation text (expired link, taken name, weak password) is safe to show. */
export function accountErrorMessage(error: unknown): string {
	if (error instanceof ApiError) {
		if (error.status === 429) {
			return "Too many attempts. Wait a moment and try again.";
		}
		return error.message;
	}
	return "Could not reach the server. Try again.";
}
