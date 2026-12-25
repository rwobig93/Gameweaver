import type { StatusState } from "@/components/status";

/** Maps the state a host reports for a server to the shared status vocabulary. */
export function serverStatus(actualState: string): StatusState | (string & {}) {
	if (actualState === "running") {
		return "ready";
	}
	if (actualState === "failed") {
		return "error";
	}
	return actualState;
}

/** "3 d 4 h", "5 h 12 min", "7 min" or "under a minute". */
export function formatDuration(ms: number): string {
	const minutes = Math.floor(Math.max(0, ms) / 60_000);
	if (minutes < 1) {
		return "under a minute";
	}
	const days = Math.floor(minutes / 1440);
	const hours = Math.floor((minutes % 1440) / 60);
	if (days > 0) {
		return `${days} d ${hours} h`;
	}
	if (hours > 0) {
		return `${hours} h ${minutes % 60} min`;
	}
	return `${minutes} min`;
}

export function formatGiB(bytes: number): string {
	return `${(bytes / 1024 ** 3).toFixed(1)} GiB`;
}

export function percent(used: number, total: number): number {
	return total > 0 ? Math.min(100, Math.max(0, (used / total) * 100)) : 0;
}

export const hrefs = {
	server: (id: string): string => `/servers/${encodeURIComponent(id)}`,
	host: (id: string): string => `/hosts/${encodeURIComponent(id)}`,
	hosts: "/hosts",
	newServer: "/servers/new",
} as const;

/** Reason codes a host reports with a server state; `user` adds nothing to the state itself. */
const STATE_REASONS: Record<string, string> = {
	user: "",
	crash: "the process ended unexpectedly",
	reconcile: "changed by the automatic state check",
	boot: "changed when the host service started",
	host_reboot: "the host restarted",
	reattached: "kept running while the host service restarted",
	stalled: "still starting after the expected time",
	unresponsive: "not answering its health check",
	heartbeat: "the host stopped responding",
};

/** A state reason in words; free text passes through and null means there is nothing worth saying. */
export function describeReason(reason: string | null | undefined): string | null {
	if (!reason) {
		return null;
	}
	return (Object.hasOwn(STATE_REASONS, reason) ? STATE_REASONS[reason] : reason) || null;
}

/** Rewrites the codes inside an attention reason such as "The server crashed (crash)" or "server_start failed". */
export function attentionReason(reason: string): string {
	if (Object.hasOwn(STATE_REASONS, reason)) {
		const words = describeReason(reason) ?? "";
		return words.charAt(0).toUpperCase() + words.slice(1);
	}
	const coded = /^(The server \w+) \((\w+)\)$/.exec(reason);
	if (coded) {
		const words = describeReason(coded[2]);
		return words ? `${coded[1]}: ${words}` : (coded[1] ?? reason);
	}
	const command = /^([a-z]+(?:_[a-z]+)+) failed$/.exec(reason)?.[1];
	return command ? `${command.charAt(0).toUpperCase()}${command.slice(1).replaceAll("_", " ")} failed` : reason;
}
