import { z } from "zod";

const text = z.string().trim().max(128).optional().catch(undefined);
const day = z
	.string()
	.regex(/^\d{4}-\d{2}-\d{2}$/)
	.optional()
	.catch(undefined);

/** URL state of the audit page: every filter plus the event open in the detail view. Invalid values fall back to unset. */
export const auditSearchSchema = z.object({
	actor: text,
	action: text,
	target_type: text,
	target_id: text,
	outcome: z.enum(["success", "denied", "error"]).optional().catch(undefined),
	request_id: text,
	from: day,
	to: day,
	event: z.string().max(64).optional().catch(undefined),
});

export type AuditSearch = z.infer<typeof auditSearchSchema>;

export const FILTER_KEYS = ["actor", "action", "target_type", "target_id", "outcome", "request_id", "from", "to"] as const;

/** The search with empty strings removed so they stay out of the URL. */
export function cleanSearch(search: Record<string, string | undefined>): Record<string, string> {
	return Object.fromEntries(Object.entries(search).filter((pair): pair is [string, string] => pair[1] !== undefined && pair[1] !== ""));
}
