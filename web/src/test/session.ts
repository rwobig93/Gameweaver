import type { Session } from "@/features/shell/session";

export function fakeSession(
	overrides: { admin?: boolean; verbs?: string[]; smtpRequired?: boolean; proxyMisconfigured?: boolean; banners?: Session["banners"] } = {},
): Session {
	return {
		csrf: { header: "x-gw-csrf", value: "1" },
		insecure_cookie: false,
		permissions: { admin: overrides.admin ?? false, roles: [], verbs: overrides.verbs ?? [] },
		session: {
			absolute_expiry: "2030-01-01T00:00:00Z",
			created_at: "2029-01-01T00:00:00Z",
			mfa_enrollment_required: false,
			mfa_satisfied: true,
			mfa_verified_at: null,
		},
		setup: { smtp_required: overrides.smtpRequired ?? false, proxy_misconfigured: overrides.proxyMisconfigured ?? false },
		banners: overrides.banners ?? { top: null, bottom: null },
		user: { display_name: "Ada Lovelace", email: "ada@example.test", email_verified: true, id: "u1", kind: "user", username: "ada" },
	};
}
