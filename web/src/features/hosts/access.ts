import { useQuery } from "@tanstack/react-query";
import { queryKeys } from "@/lib/api/keys";
import { hostsApi } from "./api";

export const HOST_VERBS = { manage: "host.manage", permissions: "host.permissions" } as const;

export interface HostAccess {
	/** Whether the viewer holds `verb` on this host; false until the server has answered. */
	can: (verb: string) => boolean;
}

/** What the viewer may do on one host, from the server's permission summary; controls the viewer lacks are not rendered. */
export function useHostAccess(hostId: string): HostAccess {
	const summary = useQuery({ queryKey: queryKeys.hosts.permissions(hostId), queryFn: () => hostsApi.permissions(hostId), retry: false });
	const data = summary.data;
	return { can: (verb) => Boolean(data) && (data?.admin === true || data?.verbs.includes(verb) === true) };
}
