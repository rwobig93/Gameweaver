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
