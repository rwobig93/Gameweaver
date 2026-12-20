import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type JobView = components["schemas"]["JobView"];
export type RunView = components["schemas"]["RunView"];

/** Calls behind the jobs page. */
export class JobsApi {
	public async list(): Promise<JobView[]> {
		return unwrap(await api.GET("/api/v1/jobs"));
	}

	public async run(name: string): Promise<void> {
		unwrap(await api.POST("/api/v1/jobs/{name}/run", { params: { path: { name } } }));
	}

	public async setEnabled(name: string, enabled: boolean): Promise<JobView> {
		return unwrap(await api.PATCH("/api/v1/jobs/{name}", { params: { path: { name } }, body: { enabled } }));
	}

	/** Replaces the schedule with `schedule`, or restores the default for `null`. */
	public async setSchedule(name: string, schedule: string | null): Promise<JobView> {
		return unwrap(await api.PATCH("/api/v1/jobs/{name}", { params: { path: { name } }, body: { schedule } }));
	}
}

export const jobsApi = new JobsApi();
