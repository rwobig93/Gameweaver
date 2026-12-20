import type { Page } from "@playwright/test";
import type { components } from "../../src/lib/api/gen/schema";

type Session = components["schemas"]["SessionResponse"];

export interface SessionOptions {
	admin?: boolean;
	verbs?: string[];
	username?: string;
	displayName?: string;
	smtpRequired?: boolean;
	proxyMisconfigured?: boolean;
	banners?: Session["banners"];
	mfaVerifiedAt?: string | null;
}

/** A signed-in session response in the current API shape; tests override only what they exercise. */
export function sessionBody(options: SessionOptions = {}): Session {
	const username = options.username ?? "ada";
	return {
		banners: options.banners ?? { top: null, bottom: null },
		csrf: { header: "x-gw-csrf", value: "1" },
		insecure_cookie: false,
		permissions: {
			admin: options.admin ?? false,
			roles: options.admin ? [{ id: "r1", name: "Admin" }] : [{ id: "r2", name: "User" }],
			verbs: options.verbs ?? [],
		},
		session: {
			absolute_expiry: "2030-01-01T00:00:00Z",
			created_at: "2029-01-01T00:00:00Z",
			mfa_enrollment_required: false,
			mfa_satisfied: true,
			mfa_verified_at: options.mfaVerifiedAt ?? null,
		},
		setup: { smtp_required: options.smtpRequired ?? false, proxy_misconfigured: options.proxyMisconfigured ?? false },
		user: {
			display_name: options.displayName ?? "Ada Lovelace",
			email: `${username}@example.test`,
			email_verified: true,
			id: "u1",
			kind: "user",
			username,
		},
	} as Session;
}

/** Answers the session endpoint for a signed-in user. */
export async function signInAs(page: Page, options: SessionOptions = {}): Promise<void> {
	await page.route("**/api/v1/session", (route) => route.fulfill({ json: sessionBody(options) }));
}
