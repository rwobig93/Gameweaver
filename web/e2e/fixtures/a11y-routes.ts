/** Placeholders in a route path that the spec fills in with a seeded id. */
export type RouteParam = "userId" | "roleId" | "gameId" | "profileId" | "hostId" | "serverId";

export interface A11yRoute {
	path: string;
	/** `public` routes are visited signed out, `authed` after signing in as the seeded administrator. */
	access: "public" | "authed";
}

export const THEMES = ["dark", "darker", "hackerman", "bright"] as const;
export type A11yTheme = (typeof THEMES)[number];

/** Routes that render before the first-run setup is complete. */
export const SETUP_ROUTES: A11yRoute[] = [{ path: "/setup", access: "public" }];

export const PUBLIC_ROUTES: A11yRoute[] = [
	{ path: "/login", access: "public" },
	{ path: "/forgot-password", access: "public" },
	{ path: "/reset-password?token=seeded-token", access: "public" },
	{ path: "/register?token=seeded-token", access: "public" },
	{ path: "/accept-invitation?token=seeded-token", access: "public" },
	{ path: "/verify-email?token=seeded-token", access: "public" },
	{ path: "/mfa", access: "public" },
	{ path: "/no-such-page", access: "public" },
];

const authed = (path: string): A11yRoute => ({ path, access: "authed" });

export const AUTHED_ROUTES: A11yRoute[] = [
	authed("/"),
	authed("/servers"),
	authed("/servers/new"),
	authed("/servers/{serverId}"),
	authed("/hosts"),
	authed("/hosts/{hostId}"),
	authed("/games"),
	authed("/games/{gameId}"),
	authed("/profiles"),
	authed("/profiles/{profileId}"),
	authed("/notifications"),
	authed("/activity"),
	authed("/account"),
	authed("/account/preferences"),
	authed("/account/themes"),
	authed("/account/security"),
	authed("/account/mfa"),
	authed("/account/notifications"),
	authed("/account/notification-channels"),
	authed("/account/currency"),
	authed("/admin"),
	authed("/admin/settings"),
	authed("/admin/email"),
	authed("/admin/auth-providers"),
	authed("/admin/users"),
	authed("/admin/users/{userId}"),
	authed("/admin/roles"),
	authed("/admin/roles/{roleId}"),
	authed("/admin/audit"),
	authed("/admin/jobs"),
	authed("/admin/jobs/audit.retention"),
	authed("/admin/jobs/runs/00000000-0000-4000-8000-0000000000e1"),
	authed("/admin/security"),
	authed("/admin/ip-rules"),
	authed("/admin/notification-channels"),
	authed("/admin/troubleshoot"),
	authed("/admin/updates"),
];

export const ALL_ROUTES: A11yRoute[] = [...SETUP_ROUTES, ...PUBLIC_ROUTES, ...AUTHED_ROUTES];
