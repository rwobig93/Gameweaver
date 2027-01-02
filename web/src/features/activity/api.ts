import { type ListSearch, toListQuery } from "@/components/data";
import type { Activity } from "@/features/servers/api";
import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

/** An activity with the names of its server and host; a name is null when the caller cannot see the entity. */
export type ActivityRow = Activity;

export type ActivityPageResult = components["schemas"]["ListPage_ActivityView"];

/** Calls behind the activity page. */
export class ActivityApi {
	public async list(search: ListSearch): Promise<ActivityPageResult> {
		const { lookups, ...rest } = search;
		const query = { ...toListQuery(rest as ListSearch), "filter[lookups]": lookups === "shown" ? "true" : "false" };
		return unwrap(await api.GET("/api/v1/activity", { params: { query: query as never } }));
	}
}

export const activityApi = new ActivityApi();
