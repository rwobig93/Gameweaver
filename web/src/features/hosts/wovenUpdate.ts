import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";
import type { UpdateStatus } from "./api";

export type WovenUpdateQueued = components["schemas"]["WovenUpdateQueued"];
export type WovenUpdateBulkResult = components["schemas"]["WovenUpdateBulkResult"];
export type Activity = components["schemas"]["ActivityView"];

/** Command states after which an activity no longer changes. */
export const FINAL_STATES = new Set(["succeeded", "failed", "cancelled", "expired"]);

/** Calls behind the Woven update actions; pushes trigger the MFA step-up prompt through the transport. */
export class WovenUpdateApi {
	public async push(hostId: string, version: string, confirmPreviouslyFailed: boolean): Promise<WovenUpdateQueued> {
		return unwrap(
			await api.POST("/api/v1/hosts/{id}/woven-update", {
				params: { path: { id: hostId } },
				body: { version, confirm_previously_failed: confirmPreviouslyFailed },
			}),
		);
	}

	public async pushMany(hostIds: string[], version: string): Promise<WovenUpdateBulkResult> {
		return unwrap(await api.POST("/api/v1/hosts/woven-update", { body: { host_ids: hostIds, version } }));
	}

	public async activity(id: string): Promise<Activity> {
		return unwrap(await api.GET("/api/v1/activity/{id}", { params: { path: { id } } }));
	}
}

export const wovenUpdateApi = new WovenUpdateApi();

const REASONS: Record<string, string> = {
	unmanaged_install: "this Woven was not installed by an installer, so it cannot update itself",
	unknown_version: "the host has not reported its Woven version yet",
	bundle_missing: "the Woven bundle of this server is missing",
	bundle_invalid: "the Woven bundle of this server failed verification",
	bundle_verifying: "the Woven bundle of this server is still being verified",
	no_artifact: "there is no Woven build for this host's install kind and platform",
	check_disabled: "the update check is off, so the latest release is unknown",
	no_manifest: "no verified release manifest is cached yet",
	newer_than_target: "the host runs a newer Woven than the target",
	up_to_date: "the host already runs the target version",
	previously_failed: "the host already failed or rolled back this version",
	fallback: "the target comes from the release fallback",
	release_target: "the target is a release, not the bundled version",
	other_target: "the host's target is another version",
	disabled: "the host is disabled",
};

/** A sentence for an update-target reason code. */
export function describeReason(reason: string | null | undefined): string {
	if (!reason) {
		return "no update can be offered";
	}
	return REASONS[reason] ?? reason.replaceAll("_", " ");
}

/** Where the target version comes from, as people read it. */
export function describeSource(update: Pick<UpdateStatus, "source" | "fallback">): string {
	if (update.source === "release") {
		return update.fallback ? "Latest release (fallback)" : "Latest release";
	}
	return "Bundled with this server";
}
