import type { QueryClient } from "@tanstack/react-query";
import { queryKeys } from "@/lib/api/keys";

/** Refetches what a state change can alter; game names and host load stay as they are. */
export function refreshDashboard(client: QueryClient): Promise<unknown> {
	const keys = [queryKeys.dashboard.summary(), ["dashboard", "servers"], queryKeys.dashboard.hosts()];
	return Promise.all(keys.map((queryKey) => client.invalidateQueries({ queryKey })));
}
