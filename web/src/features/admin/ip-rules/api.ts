import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";

export type IpRuleView = components["schemas"]["IpRuleView"];
export type IpRuleListing = components["schemas"]["IpRuleListing"];
export type NewIpRule = components["schemas"]["NewIpRule"];
export type IpRuleAction = components["schemas"]["IpRuleAction"];

/** Error code of a change that would refuse the signed-in admin's own address. */
export const LOCKS_OUT_CALLER = "ip_rule_locks_out_caller";

/** True when the server refused a change because it would block the caller's own address. */
export function isLockout(error: unknown): error is ApiError {
	return error instanceof ApiError && error.code === LOCKS_OUT_CALLER;
}

/** Calls behind the IP rules page. */
export class IpRulesApi {
	public async list(): Promise<IpRuleListing> {
		return unwrap(await api.GET("/api/v1/ip-rules"));
	}

	/** Adds a manual rule; refused with `ip_rule_locks_out_caller` unless `confirm_lockout` is set when it would block the caller. */
	public async create(rule: NewIpRule): Promise<IpRuleView> {
		return unwrap(await api.POST("/api/v1/ip-rules", { body: rule }));
	}

	public async remove(id: string, confirmLockout = false): Promise<void> {
		unwrap(await api.DELETE("/api/v1/ip-rules/{id}", { params: { path: { id }, query: { confirm_lockout: confirmLockout } } }));
	}
}

export const ipRulesApi = new IpRulesApi();
