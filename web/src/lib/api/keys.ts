import type { QueryKey } from "@tanstack/react-query";

/** Query key factories, one entry per feature. Append your own; do not reorder or edit neighbours. */
export const queryKeys = {
	session: { all: () => ["session"] as const },
	notifications: { all: () => ["notifications"] as const },
	auth: { setup: () => ["auth", "setup"] as const },
	providers: { all: () => ["providers"] as const },
	mfa: { status: () => ["mfa", "status"] as const, identities: () => ["mfa", "identities"] as const },
	smtp: { settings: () => ["smtp", "settings"] as const },
	dashboard: {
		all: () => ["dashboard"] as const,
		summary: () => ["dashboard", "summary"] as const,
		servers: (scope: "favorites" | "owned") => ["dashboard", "servers", scope] as const,
		hosts: () => ["dashboard", "hosts"] as const,
		hostDetail: (id: string) => ["dashboard", "host", id] as const,
		games: () => ["dashboard", "games"] as const,
	},
	catalogue: {
		all: () => ["catalogue"] as const,
		games: () => ["catalogue", "games"] as const,
		game: (id: string) => ["catalogue", "game", id] as const,
		versions: (id: string) => ["catalogue", "game", id, "versions"] as const,
		files: (id: string) => ["catalogue", "game", id, "files"] as const,
		versionCheck: (id: string) => ["catalogue", "game", id, "version-check"] as const,
		builtins: () => ["catalogue", "builtins"] as const,
		profiles: () => ["catalogue", "profiles"] as const,
		profile: (id: string) => ["catalogue", "profile", id] as const,
		preview: (gameId: string, sharedProfileId: string | null) => ["catalogue", "preview", gameId, sharedProfileId] as const,
	},
	wizard: {
		games: () => ["wizard", "games"] as const,
		profiles: (gameId: string) => ["wizard", "profiles", gameId] as const,
		options: (gameId: string, hostId: string | null) => ["wizard", "options", gameId, hostId] as const,
	},
	serverConsole: {
		snapshot: (id: string, step: string | null) => ["server", id, "console", step] as const,
		logs: (id: string) => ["server", id, "logs"] as const,
		tail: (id: string, key: string, lines: number) => ["server", id, "logs", key, lines] as const,
	},
	serverMetrics: {
		history: (id: string, range: string) => ["server", id, "metrics", range] as const,
	},
	schedules: {
		list: (id: string) => ["server", id, "schedules"] as const,
		runs: (id: string, scheduleId: string) => ["server", id, "schedules", scheduleId, "runs"] as const,
		preview: (id: string, kind: string, schedule: string, tz: string) => ["server", id, "schedule-preview", kind, schedule, tz] as const,
	},
	servers: {
		all: () => ["servers"] as const,
		lists: () => ["servers", "lists"] as const,
		detail: (id: string) => ["servers", "detail", id] as const,
		config: (id: string) => ["servers", "detail", id, "config"] as const,
		override: (profileId: string) => ["servers", "override", profileId] as const,
		game: (gameId: string) => ["servers", "game", gameId] as const,
		activity: (id: string) => ["servers", "detail", id, "activity"] as const,
		backups: (id: string) => ["servers", "detail", id, "backups"] as const,
		backupSettings: (id: string) => ["servers", "detail", id, "backup-settings"] as const,
		files: (id: string, path: string) => ["servers", "detail", id, "files", path] as const,
		mods: (id: string) => ["servers", "detail", id, "mods"] as const,
		grants: (id: string) => ["servers", "detail", id, "grants"] as const,
		roles: () => ["servers", "roles"] as const,
	},
	hosts: {
		all: () => ["hosts"] as const,
		lists: () => ["hosts", "lists"] as const,
		detail: (id: string) => ["hosts", "detail", id] as const,
		history: (id: string, range: string) => ["hosts", "detail", id, "metrics", range] as const,
		servers: (id: string) => ["hosts", "detail", id, "servers"] as const,
		grants: (id: string) => ["hosts", "detail", id, "grants"] as const,
		serverCounts: () => ["hosts", "server-counts"] as const,
		enrollWatch: () => ["hosts", "enroll-watch"] as const,
	},
};

/**
 * Queries to refetch when a topic reports `resync_required`, keyed by the part of the topic before the first colon.
 * Append one line per topic family.
 */
export const topicQueries: Record<string, (id: string) => QueryKey[]> = {
	notifications: () => [queryKeys.notifications.all()],
	host: (id) => [queryKeys.hosts.detail(id), queryKeys.hosts.lists()],
	server: (id) => [queryKeys.servers.detail(id), queryKeys.servers.lists()],
};

/** The queries mapped to a topic key such as `server:abc`; empty when the family has no mapping. */
export function queriesForTopic(topic: string): QueryKey[] {
	const [family = "", ...rest] = topic.split(":");
	return topicQueries[family]?.(rest.join(":")) ?? [];
}
