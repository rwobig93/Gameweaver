import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type JobView = components["schemas"]["JobView"];
export type RunView = components["schemas"]["RunView"];
export type RunLog = components["schemas"]["RunLog"];
export type RunPage = components["schemas"]["ListPage_RunView"];

/** Calls behind the job pages. */
export class JobsApi {
	public async list(): Promise<JobView[]> {
		return unwrap(await api.GET("/api/v1/jobs"));
	}

	/** Starts the job and answers with the id of the run. */
	public async run(name: string): Promise<string> {
		return unwrap(await api.POST("/api/v1/jobs/{name}/run", { params: { path: { name } } })).run_id;
	}

	public async setEnabled(name: string, enabled: boolean): Promise<JobView> {
		return unwrap(await api.PATCH("/api/v1/jobs/{name}", { params: { path: { name } }, body: { enabled } }));
	}

	/** Replaces the schedule with `schedule`, or restores the default for `null`. */
	public async setSchedule(name: string, schedule: string | null): Promise<JobView> {
		return unwrap(await api.PATCH("/api/v1/jobs/{name}", { params: { path: { name } }, body: { schedule } }));
	}

	/** Runs of the job, newest first. */
	public async runs(name: string, page: number, perPage: number): Promise<RunPage> {
		return unwrap(await api.GET("/api/v1/jobs/{name}/runs", { params: { path: { name }, query: { page, per_page: perPage } } }));
	}

	public async getRun(id: string): Promise<RunView> {
		return unwrap(await api.GET("/api/v1/jobs/runs/{id}", { params: { path: { id } } }));
	}

	/** Log lines after number `after`. */
	public async log(id: string, after: number): Promise<RunLog> {
		return unwrap(await api.GET("/api/v1/jobs/runs/{id}/log", { params: { path: { id }, query: { after } } }));
	}

	public async cancel(id: string): Promise<RunView> {
		return unwrap(await api.POST("/api/v1/jobs/runs/{id}/cancel", { params: { path: { id } } }));
	}
}

export const jobsApi = new JobsApi();
