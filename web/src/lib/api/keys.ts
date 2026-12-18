import type { QueryKey } from "@tanstack/react-query";

/** Query key factories, one entry per feature. Append your own; do not reorder or edit neighbours. */
export const queryKeys = {
	session: { all: () => ["session"] as const },
	notifications: { all: () => ["notifications"] as const },
	auth: { setup: () => ["auth", "setup"] as const },
	providers: { all: () => ["providers"] as const },
	mfa: { status: () => ["mfa", "status"] as const, identities: () => ["mfa", "identities"] as const },
	smtp: { settings: () => ["smtp", "settings"] as const },
};

/**
 * Queries to refetch when a topic reports `resync_required`, keyed by the part of the topic before the first colon.
 * Append one line per topic family.
 */
export const topicQueries: Record<string, (id: string) => QueryKey[]> = {
	notifications: () => [queryKeys.notifications.all()],
};

/** The queries mapped to a topic key such as `server:abc`; empty when the family has no mapping. */
export function queriesForTopic(topic: string): QueryKey[] {
	const [family = "", ...rest] = topic.split(":");
	return topicQueries[family]?.(rest.join(":")) ?? [];
}
