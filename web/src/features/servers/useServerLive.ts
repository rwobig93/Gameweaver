import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { type Server, serversApi } from "./api";

export interface ServerLive {
	server: Server | undefined;
	query: ReturnType<typeof useQuery<Server>>;
	/** Players online from the newest live sample; null while none arrived. */
	players: number | null;
}

/**
 * One server kept current by `server:{id}`: state changes are written into the cached detail, activity events refresh
 * the activity list, and live samples supply the player count. `onRemoved` runs when the server was removed.
 */
export function useServerLive(serverId: string, onRemoved?: () => void): ServerLive {
	const client = useQueryClient();
	const query = useQuery({ queryKey: queryKeys.servers.detail(serverId), queryFn: () => serversApi.get(serverId) });
	const [players, setPlayers] = useState<number | null>(null);
	const refresh = (): void => {
		void client.invalidateQueries({ queryKey: queryKeys.servers.detail(serverId) });
		void client.invalidateQueries({ queryKey: queryKeys.servers.lists() });
	};
	useTopic(
		`server:${serverId}`,
		(payload) => {
			if (payload.type === "server_state") {
				if (payload.removed) {
					onRemoved?.();
					return;
				}
				client.setQueryData<Server>(queryKeys.servers.detail(serverId), (current) =>
					current
						? {
								...current,
								actual_state: payload.state,
								desired_state: payload.desired_state,
								state_reason: payload.reason ?? null,
								state_changed_at: payload.at,
								deleting: payload.deleting,
							}
						: current,
				);
				if (payload.state !== "running") {
					setPlayers(null);
				}
				void client.invalidateQueries({ queryKey: queryKeys.servers.lists() });
			} else if (payload.type === "activity") {
				void client.invalidateQueries({ queryKey: queryKeys.servers.activity(serverId) });
				if (["succeeded", "failed", "cancelled", "expired"].includes(payload.activity.state)) {
					refresh();
					void client.invalidateQueries({ queryKey: queryKeys.servers.backups(serverId) });
					void client.invalidateQueries({ queryKey: queryKeys.servers.mods(serverId) });
					void client.invalidateQueries({ queryKey: ["servers", "detail", serverId, "files"] });
				}
			} else if (payload.type === "server_metrics") {
				setPlayers(payload.players ?? null);
			}
		},
		{ onResync: refresh },
	);
	return { server: query.data, query, players };
}
