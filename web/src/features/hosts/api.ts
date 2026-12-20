import { type ListSearch, toListQuery } from "@/components/data";
import type { MetricsRange } from "@/features/metrics/api";
import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";
import type { Inventory } from "@/lib/protocol/gen/woven/Inventory";

export type HostSummary = components["schemas"]["HostSummary"];
export type HostDetailView = components["schemas"]["HostDetail"];
export type HostList = components["schemas"]["ListPage_HostSummary"];
export type HostMetricsHistory = components["schemas"]["MetricsHistory"];
export type HostMetricPoint = components["schemas"]["MetricPoint"];
export type LiveMetrics = components["schemas"]["LiveMetricsView"];
export type HostGrant = components["schemas"]["GrantView"];
export type HostServer = components["schemas"]["ListPage_ServerView"]["items"][number];
export type UpdateStatus = components["schemas"]["UpdateStatus"];
export type PermissionSummary = components["schemas"]["PermissionSummary"];
export type Allotment = components["schemas"]["AllotmentView"];
export type AllotmentChange = components["schemas"]["PutAllotment"];

/** The host detail with its inventory typed as the protocol's `Inventory`. */
export type HostDetail = Omit<HostDetailView, "inventory"> & { inventory: Inventory | null };

export type HostEnrollmentView = components["schemas"]["HostEnrollmentView"];
export type NewEnrollment = components["schemas"]["NewEnrollment"];

const PAGE_SIZE = 200;

/** Calls behind the hosts pages. */
export class HostsApi {
	public async list(search: ListSearch): Promise<HostList> {
		return unwrap(await api.GET("/api/v1/hosts", { params: { query: toListQuery(search) as never } }));
	}

	/** Every visible host, for counts and the enrollment watcher. */
	public async all(): Promise<HostSummary[]> {
		return unwrap(await api.GET("/api/v1/hosts", { params: { query: { sort: "name", dir: "asc", per_page: PAGE_SIZE } } })).items;
	}

	public async get(id: string): Promise<HostDetail> {
		return unwrap(await api.GET("/api/v1/hosts/{id}", { params: { path: { id } } })) as HostDetail;
	}

	public async history(id: string, range: MetricsRange): Promise<HostMetricsHistory> {
		return unwrap(await api.GET("/api/v1/hosts/{id}/metrics", { params: { path: { id }, query: { range } } }));
	}

	public async setPortRanges(id: string, portRanges: string): Promise<HostDetail> {
		return unwrap(await api.PATCH("/api/v1/hosts/{id}", { params: { path: { id } }, body: { port_ranges: portRanges } })) as HostDetail;
	}

	public async rename(id: string, name: string): Promise<HostDetail> {
		return unwrap(await api.PATCH("/api/v1/hosts/{id}", { params: { path: { id } }, body: { name } })) as HostDetail;
	}

	public async allotment(id: string): Promise<Allotment> {
		return unwrap(await api.GET("/api/v1/hosts/{id}/allotment", { params: { path: { id } } }));
	}

	public async setAllotment(id: string, body: AllotmentChange): Promise<Allotment> {
		return unwrap(await api.PUT("/api/v1/hosts/{id}/allotment", { params: { path: { id } }, body }));
	}

	public async disable(id: string): Promise<void> {
		unwrap(await api.POST("/api/v1/hosts/{id}/disable", { params: { path: { id } } }));
	}

	public async remove(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/hosts/{id}", { params: { path: { id } } }));
	}

	public async createEnrollment(body: NewEnrollment): Promise<HostEnrollmentView> {
		return unwrap(await api.POST("/api/v1/hosts/enrollments", { body }));
	}

	/** Servers placed on the host, which also carry the allocated ports. */
	public async servers(id: string): Promise<HostServer[]> {
		const query = { sort: "name", dir: "asc", per_page: PAGE_SIZE, "filter[host_id]": id };
		return unwrap(await api.GET("/api/v1/servers", { params: { query: query as never } })).items;
	}

	/** All visible servers, to count them per host. */
	public async serverCounts(): Promise<Map<string, number>> {
		const items = unwrap(await api.GET("/api/v1/servers", { params: { query: { per_page: PAGE_SIZE } } })).items;
		const counts = new Map<string, number>();
		for (const item of items) {
			counts.set(item.host_id, (counts.get(item.host_id) ?? 0) + 1);
		}
		return counts;
	}

	/** What the caller may do on this host, so only working controls are rendered. */
	public async permissions(id: string): Promise<PermissionSummary> {
		return unwrap(await api.GET("/api/v1/hosts/{id}/permissions", { params: { path: { id } } }));
	}

	public async addGrant(id: string, principalType: "user" | "role", principalId: string, permission: string): Promise<void> {
		const body = { scope_type: "host", scope_id: id, principal_type: principalType, principal_id: principalId, permission };
		unwrap(await api.POST("/api/v1/grants", { body }));
	}

	public async removeGrant(grantId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/grants/{id}", { params: { path: { id: grantId } } }));
	}

	public async grants(id: string): Promise<HostGrant[]> {
		return unwrap(await api.GET("/api/v1/grants", { params: { query: { scope_type: "host", scope_id: id } } }));
	}
}

export const hostsApi = new HostsApi();
