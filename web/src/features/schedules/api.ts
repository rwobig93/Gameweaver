import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

/** What a schedule does; the schema types these as plain strings. */
export type TaskAction = "restart" | "command" | "rcon" | "backup" | "update" | "cleanup";

/** How a schedule's times are written. */
export type ScheduleKind = "cron" | "daily_at";

export type Schedule = components["schemas"]["ScheduleView"];
export type ScheduleList = components["schemas"]["ScheduleList"];
export type ScheduleBody = components["schemas"]["ScheduleBody"];
export type ScheduleRun = components["schemas"]["ScheduleRunView"];
export type SchedulePreview = components["schemas"]["Preview"];

/** Calls behind the scheduled tasks tab. */
export class SchedulesApi {
	public async list(id: string): Promise<ScheduleList> {
		return unwrap(await api.GET("/api/v1/servers/{id}/schedules", { params: { path: { id } } }));
	}

	public async create(id: string, body: ScheduleBody): Promise<Schedule> {
		return unwrap(await api.POST("/api/v1/servers/{id}/schedules", { params: { path: { id } }, body }));
	}

	public async replace(id: string, scheduleId: string, body: ScheduleBody): Promise<Schedule> {
		return unwrap(await api.PUT("/api/v1/servers/{id}/schedules/{schedule_id}", { params: { path: { id, schedule_id: scheduleId } }, body }));
	}

	public async remove(id: string, scheduleId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/servers/{id}/schedules/{schedule_id}", { params: { path: { id, schedule_id: scheduleId } } }));
	}

	public async run(id: string, scheduleId: string): Promise<ScheduleRun> {
		return unwrap(await api.POST("/api/v1/servers/{id}/schedules/{schedule_id}/run", { params: { path: { id, schedule_id: scheduleId } } }));
	}

	public async runs(id: string, scheduleId: string): Promise<ScheduleRun[]> {
		return unwrap(await api.GET("/api/v1/servers/{id}/schedules/{schedule_id}/runs", { params: { path: { id, schedule_id: scheduleId } } })).items;
	}

	public async preview(id: string, kind: ScheduleKind, schedule: string, tz: string): Promise<SchedulePreview> {
		return unwrap(await api.POST("/api/v1/servers/{id}/schedule-preview", { params: { path: { id } }, body: { kind, schedule, tz } }));
	}
}

export const schedulesApi = new SchedulesApi();
