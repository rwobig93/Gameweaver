import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type UpdateStatus = components["schemas"]["UpdateStatusView"];
export type UpdateSource = components["schemas"]["UpdateSource"];
export type AttemptView = components["schemas"]["UpdateAttemptView"];
export type RollbackView = components["schemas"]["UpdateRollbackView"];
export type RestoreNotice = components["schemas"]["DbRestoreNotice"];
export type ToolProblem = components["schemas"]["PgToolProblem"];

/** What an apply asks for. */
export interface ApplyRequest {
	version: string;
	ack_no_db_rollback: boolean;
	confirm_failed_version: boolean;
}

/** Calls behind the Updates page; apply and rollback trigger the MFA step-up prompt through the transport. */
export class UpdatesApi {
	public async status(): Promise<UpdateStatus> {
		return unwrap(await api.GET("/api/v1/updates/status"));
	}

	public async check(): Promise<UpdateStatus> {
		return unwrap(await api.POST("/api/v1/updates/check"));
	}

	public async apply(request: ApplyRequest): Promise<void> {
		unwrap(await api.POST("/api/v1/updates/apply", { body: request }));
	}

	public async rollback(ackNoDbRollback: boolean): Promise<void> {
		unwrap(await api.POST("/api/v1/updates/rollback", { body: { ack_no_db_rollback: ackNoDbRollback } }));
	}

	public async dismissRestore(id: string): Promise<void> {
		unwrap(await api.POST("/api/v1/updates/restores/{id}/dismiss", { params: { path: { id } } }));
	}
}

export const updatesApi = new UpdatesApi();
