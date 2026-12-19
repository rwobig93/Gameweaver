import type { ComponentType } from "react";
import {
	MdAutorenew,
	MdCloudDone,
	MdCloudOff,
	MdDeleteSweep,
	MdDownload,
	MdError,
	MdHelp,
	MdHourglassTop,
	MdLinkOff,
	MdPauseCircle,
	MdPlayCircle,
	MdSystemUpdateAlt,
	MdWarning,
} from "react-icons/md";

/** Server lifecycle states reported by Woven. */
export const SERVER_STATUSES = [
	"not_installed",
	"stopped",
	"starting",
	"ready",
	"stalled",
	"stopping",
	"crashed",
	"installing",
	"updating",
	"uninstalling",
	"error",
] as const;

/** Host connection and enrollment states. */
export const HOST_STATUSES = ["online", "offline", "disabled", "connecting", "pending_enrollment", "revoked"] as const;

export type ServerStatus = (typeof SERVER_STATUSES)[number];
export type HostStatus = (typeof HOST_STATUSES)[number];
export type StatusState = ServerStatus | HostStatus | "unknown";

export type StatusTone = "success" | "info" | "warning" | "error" | "neutral";

export interface StatusDefinition {
	label: string;
	tone: StatusTone;
	icon: ComponentType<{ "aria-hidden"?: boolean; className?: string }>;
	/** Transitional states animate their icon. */
	busy?: boolean;
	/** Existing attention-ring effect class for states that need to be noticed. */
	effect?: "border-pulse-error" | "border-pulse-warning";
}

export const STATUS_DEFINITIONS: Record<StatusState, StatusDefinition> = {
	not_installed: { label: "Not installed", tone: "neutral", icon: MdDownload },
	stopped: { label: "Stopped", tone: "neutral", icon: MdPauseCircle },
	starting: { label: "Starting", tone: "info", icon: MdHourglassTop, busy: true },
	ready: { label: "Running", tone: "success", icon: MdPlayCircle },
	stalled: { label: "Not responding", tone: "warning", icon: MdWarning, effect: "border-pulse-warning" },
	stopping: { label: "Stopping", tone: "info", icon: MdHourglassTop, busy: true },
	crashed: { label: "Crashed", tone: "error", icon: MdError, effect: "border-pulse-error" },
	installing: { label: "Installing", tone: "info", icon: MdDownload, busy: true },
	updating: { label: "Updating", tone: "info", icon: MdSystemUpdateAlt, busy: true },
	uninstalling: { label: "Uninstalling", tone: "info", icon: MdDeleteSweep, busy: true },
	error: { label: "Error", tone: "error", icon: MdError, effect: "border-pulse-error" },
	online: { label: "Online", tone: "success", icon: MdCloudDone },
	offline: { label: "Offline", tone: "error", icon: MdCloudOff, effect: "border-pulse-error" },
	connecting: { label: "Connecting", tone: "info", icon: MdAutorenew, busy: true },
	pending_enrollment: { label: "Awaiting enrollment", tone: "warning", icon: MdHourglassTop },
	revoked: { label: "Revoked", tone: "error", icon: MdLinkOff },
	disabled: { label: "Disabled", tone: "warning", icon: MdPauseCircle },
	unknown: { label: "Unknown", tone: "neutral", icon: MdHelp },
};

export const ALL_STATUSES = Object.keys(STATUS_DEFINITIONS) as StatusState[];

/** Definition for a state; values outside the vocabulary (a newer server) fall back to `unknown`. */
export function statusDefinition(state: string): StatusDefinition {
	return Object.hasOwn(STATUS_DEFINITIONS, state) ? STATUS_DEFINITIONS[state as StatusState] : STATUS_DEFINITIONS.unknown;
}
