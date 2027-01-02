import { type ListSearch, toListQuery } from "@/components/data";
import type { Activity } from "@/features/servers/api";
import { api, unwrap } from "@/lib/api/client";

/** An activity with the names of its server and host; a name is null when the caller cannot see the entity. */
export type ActivityRow = Activity & { host_name: string | null; server_name: string | null };

export interface ActivityPageResult {
	items: ActivityRow[];
	total: number;
}

/** Calls behind the activity page. */
export class ActivityApi {
	public async list(search: ListSearch): Promise<ActivityPageResult> {
		const { lookups, ...rest } = search;
		const query = { ...toListQuery(rest as ListSearch), "filter[lookups]": lookups === "shown" ? "true" : "false" };
		return unwrap(await api.GET("/api/v1/activity", { params: { query: query as never } })) as unknown as ActivityPageResult;
	}
}

export const activityApi = new ActivityApi();
