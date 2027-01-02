import { filterTerms, matchesFilter } from "@/components/filter";
import { formatDateTime } from "@/lib/format/dateTime";
import type { IpRuleView } from "./api";

export type ActionFilter = "all" | "allow" | "deny";
export type SourceFilter = "all" | "manual" | "auto";
export type StatusFilter = "all" | "active" | "expired";

export interface RuleFilters {
	action: ActionFilter;
	source: SourceFilter;
	status: StatusFilter;
	/** Words that each occur in the address, reason, author, source or action. */
	text: string;
}

export const NO_FILTERS: RuleFilters = { action: "all", source: "all", status: "all", text: "" };

/** Expiry choices of a new rule, in seconds; `never` keeps the rule until it is removed. */
export const EXPIRY_OPTIONS: readonly { value: string; label: string; seconds: number | null }[] = [
	{ value: "never", label: "Never", seconds: null },
	{ value: "1h", label: "In 1 hour", seconds: 3600 },
	{ value: "1d", label: "In 1 day", seconds: 86_400 },
	{ value: "7d", label: "In 7 days", seconds: 604_800 },
	{ value: "30d", label: "In 30 days", seconds: 2_592_000 },
];

/** The rules matching every filter, in the server's order. */
export function filterRules(rules: readonly IpRuleView[], filters: RuleFilters): IpRuleView[] {
	const terms = filterTerms(filters.text);
	return rules.filter(
		(rule) =>
			matchesFilter([rule.cidr, rule.reason, rule.created_by_name, rule.source === "auto" ? "Automatic" : "Manual", rule.action], terms) &&
			(filters.action === "all" || rule.action === filters.action) &&
			(filters.source === "all" || rule.source === filters.source) &&
			(filters.status === "all" || (filters.status === "active") === rule.active),
	);
}

/** Automatic blocks still in force, the one ending soonest first. */
export function activeAutoBlocks(rules: readonly IpRuleView[]): IpRuleView[] {
	return rules.filter((rule) => rule.source === "auto" && rule.active).sort((a, b) => (a.expires_at ?? "").localeCompare(b.expires_at ?? ""));
}

/** When the rule stops applying, for display. */
export function expiryText(rule: IpRuleView): string {
	if (!rule.expires_at) {
		return "Never";
	}
	const at = formatDateTime(rule.expires_at);
	return rule.active ? at : `Expired ${at}`;
}

/** True when the filters hide some rules. */
export function isFiltered(filters: RuleFilters): boolean {
	return filters.action !== "all" || filters.source !== "all" || filters.status !== "all" || filterTerms(filters.text).length > 0;
}
