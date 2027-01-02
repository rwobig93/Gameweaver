import type { QueryKey } from "@tanstack/react-query";

/** Query key factories, one entry per feature. Append your own; do not reorder or edit neighbors. */
export const queryKeys = {
	session: { all: () => ["session"] as const },
	notifications: {
		all: () => ["notifications"] as const,
		unread: () => ["notifications", "unread"] as const,
		list: (unreadOnly: boolean) => ["notifications", "list", unreadOnly] as const,
		preferences: () => ["notifications", "preferences"] as const,
		ownChannels: () => ["notifications", "own-channels"] as const,
	},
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
	catalog: {
		all: () => ["catalog"] as const,
		games: () => ["catalog", "games"] as const,
		game: (id: string) => ["catalog", "game", id] as const,
		versions: (id: string) => ["catalog", "game", id, "versions"] as const,
		files: (id: string) => ["catalog", "game", id, "files"] as const,
		versionCheck: (id: string) => ["catalog", "game", id, "version-check"] as const,
		discovery: (id: string) => ["catalog", "game", id, "discovery"] as const,
		builtins: () => ["catalog", "builtins"] as const,
		status: () => ["catalog", "status"] as const,
		updates: () => ["catalog", "updates"] as const,
		linkPreview: (id: string) => ["catalog", "game", id, "link-preview"] as const,
		profiles: () => ["catalog", "profiles"] as const,
		profile: (id: string) => ["catalog", "profile", id] as const,
		preview: (gameId: string, sharedProfileId: string | null) => ["catalog", "preview", gameId, sharedProfileId] as const,
	},
	wizard: {
		games: () => ["wizard", "games"] as const,
		profiles: (gameId: string) => ["wizard", "profiles", gameId] as const,
		options: (gameId: string, hostId: string | null, sharedProfileId: string | null) => ["wizard", "options", gameId, hostId, sharedProfileId] as const,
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
	currency: {
		all: () => ["currency"] as const,
		statement: (limit: number, offset: number) => ["currency", "statement", limit, offset] as const,
		gameCost: (gameId: string) => ["currency", "game", gameId] as const,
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
		permissions: (id: string) => ["servers", "detail", id, "permissions"] as const,
	},
	account: {
		preferences: () => ["account", "preferences"] as const,
		sessions: () => ["account", "sessions"] as const,
		tokens: () => ["account", "tokens"] as const,
		identities: () => ["account", "identities"] as const,
	},
	people: { lookup: (text: string) => ["people", "lookup", text] as const },
	hosts: {
		all: () => ["hosts"] as const,
		lists: () => ["hosts", "lists"] as const,
		detail: (id: string) => ["hosts", "detail", id] as const,
		history: (id: string, range: string) => ["hosts", "detail", id, "metrics", range] as const,
		servers: (id: string) => ["hosts", "detail", id, "servers"] as const,
		grants: (id: string) => ["hosts", "detail", id, "grants"] as const,
		serverCounts: () => ["hosts", "server-counts"] as const,
		allotment: (id: string) => ["hosts", "detail", id, "allotment"] as const,
		enrollWatch: () => ["hosts", "enroll-watch"] as const,
		permissions: (id: string) => ["hosts", "detail", id, "permissions"] as const,
	},
	admin: {
		settings: () => ["admin", "settings"] as const,
		smtpStatus: () => ["admin", "smtp-status"] as const,
		smtpOutbox: () => ["admin", "smtp-outbox"] as const,
		providers: () => ["admin", "providers"] as const,
		roles: () => ["admin", "roles"] as const,
		catalog: () => ["admin", "catalog"] as const,
		users: () => ["admin", "users"] as const,
		user: (id: string) => ["admin", "users", "detail", id] as const,
		invitations: () => ["admin", "invitations"] as const,
		serviceTokens: (id: string) => ["admin", "users", "detail", id, "tokens"] as const,
		role: (id: string) => ["admin", "roles", "detail", id] as const,
		audit: () => ["admin", "audit"] as const,
		jobs: () => ["admin", "jobs"] as const,
		jobRuns: (name: string, page: number) => ["admin", "jobs", "runs", name, page] as const,
		jobRun: (id: string) => ["admin", "jobs", "run", id] as const,
		notificationChannels: () => ["admin", "notification-channels"] as const,
		ipRules: () => ["admin", "ip-rules"] as const,
	},
	watch: { state: (kind: string, id: string) => ["watch", kind, id] as const },
	updates: { status: () => ["updates", "status"] as const },
	wovenBundle: { status: () => ["updates", "woven-bundle"] as const, installers: () => ["hosts", "woven-installers"] as const },
	activity: { all: () => ["activity"] as const },
};

/**
 * Queries to refetch when a topic reports `resync_required`, keyed by the part of the topic before the first colon.
 * Append one line per topic family.
 */
export const topicQueries: Record<string, (id: string) => QueryKey[]> = {
	notifications: () => [queryKeys.notifications.all()],
	host: (id) => [queryKeys.hosts.detail(id), queryKeys.hosts.lists()],
	server: (id) => [queryKeys.servers.detail(id), queryKeys.servers.lists(), queryKeys.servers.permissions(id)],
	system: () => [queryKeys.updates.status()],
	jobs: () => [queryKeys.admin.jobs()],
	job: (id) => [queryKeys.admin.jobRun(id)],
};

/** The queries mapped to a topic key such as `server:abc`; empty when the family has no mapping. */
export function queriesForTopic(topic: string): QueryKey[] {
	const [family = "", ...rest] = topic.split(":");
	return topicQueries[family]?.(rest.join(":")) ?? [];
}
