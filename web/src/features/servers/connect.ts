import type { HostDetail } from "@/features/hosts/api";
import type { Game, Server } from "./api";

const LOOPBACK = /^(127\.|::1$|fe80:|0\.0\.0\.0$)/i;

/** The first address of the host's network interfaces that is not loopback or link-local; IPv4 before IPv6. */
export function hostAddress(host: Pick<HostDetail, "inventory"> | undefined): string | null {
	const addresses = (host?.inventory?.nics ?? []).flatMap((nic) => nic.addresses).filter((address) => !LOOPBACK.test(address));
	return addresses.find((address) => !address.includes(":")) ?? addresses[0] ?? null;
}

export function hostPort(address: string, port: number): string {
	return address.includes(":") ? `[${address}]:${port}` : `${address}:${port}`;
}

/** The `steam://connect/` link of a Steam game server, or null for other games. */
export function steamConnectUrl(game: Pick<Game, "source_kind" | "steam_app_id"> | undefined, address: string | null, port: number | null): string | null {
	if (game?.source_kind !== "steam" || !address || port === null) {
		return null;
	}
	return `steam://connect/${hostPort(address, port)}`;
}

/** States in which the server is changing and the lifecycle controls wait. */
export const TRANSITIONAL = new Set(["starting", "stopping", "installing", "updating", "uninstalling"]);

export function isRunning(server: Pick<Server, "actual_state">): boolean {
	return server.actual_state === "running";
}

export function isStopped(server: Pick<Server, "actual_state">): boolean {
	return server.actual_state === "stopped" || server.actual_state === "crashed" || server.actual_state === "failed";
}

/** Step keys named by a `degraded: a, b` state reason. */
export function degradedSteps(reason: string | null | undefined): string[] {
	const match = /^degraded:\s*(.+)$/i.exec(reason ?? "");
	return match?.[1]
		? match[1]
				.split(",")
				.map((key) => key.trim())
				.filter(Boolean)
		: [];
}
