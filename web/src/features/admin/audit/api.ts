import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type AuditEvent = components["schemas"]["EventView"];
export type AuditPageView = components["schemas"]["Page"];

/** Filters of the audit trail; empty values are left out of the request. */
export interface AuditFilters {
	actor?: string | undefined;
	action?: string | undefined;
	target_type?: string | undefined;
	target_id?: string | undefined;
	outcome?: string | undefined;
	request_id?: string | undefined;
	/** `YYYY-MM-DD`, start of that day in UTC. */
	from?: string | undefined;
	/** `YYYY-MM-DD`, inclusive: the range ends at the start of the next day in UTC. */
	to?: string | undefined;
}

const DAY_MS = 86_400_000;
const DAY = /^\d{4}-\d{2}-\d{2}$/;

/** RFC 3339 UTC start of a `YYYY-MM-DD` day, plus `offsetDays`; `undefined` for anything else. */
export function dayBoundary(day: string | undefined, offsetDays = 0): string | undefined {
	if (!day || !DAY.test(day)) {
		return undefined;
	}
	const start = Date.parse(`${day}T00:00:00Z`);
	if (Number.isNaN(start)) {
		return undefined;
	}
	return new Date(start + offsetDays * DAY_MS).toISOString().replace(/\.\d{3}Z$/, "Z");
}

/** Query string values for `GET /api/v1/audit`. */
export function auditQuery(filters: AuditFilters, cursor: string | undefined, limit: number): Record<string, string | number> {
	const query: Record<string, string | number> = { limit };
	for (const key of ["actor", "action", "target_type", "target_id", "outcome", "request_id"] as const) {
		const value = filters[key];
		if (value) {
			query[key] = value;
		}
	}
	const from = dayBoundary(filters.from);
	const to = dayBoundary(filters.to, 1);
	if (from) {
		query.from = from;
	}
	if (to) {
		query.to = to;
	}
	if (cursor) {
		query.cursor = cursor;
	}
	return query;
}

/** Calls behind the audit and troubleshooting pages. */
export class AuditApi {
	public async page(filters: AuditFilters, cursor: string | undefined, limit = 50): Promise<AuditPageView> {
		return unwrap(await api.GET("/api/v1/audit", { params: { query: auditQuery(filters, cursor, limit) as never } }));
	}

	/** Every event matching `filters`, newest first, up to `max` rows; `truncated` says there were more. */
	public async all(filters: AuditFilters, max: number): Promise<{ events: AuditEvent[]; truncated: boolean }> {
		const events: AuditEvent[] = [];
		let cursor: string | undefined;
		while (events.length < max) {
			const page = await this.page(filters, cursor, 200);
			events.push(...page.items);
			if (!page.next_cursor) {
				return { events: events.slice(0, max), truncated: false };
			}
			cursor = page.next_cursor;
		}
		return { events: events.slice(0, max), truncated: true };
	}
}

export const auditApi = new AuditApi();
