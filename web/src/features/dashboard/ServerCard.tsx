import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { MdPlayArrow, MdRefresh, MdStop } from "react-icons/md";
import { EntityCard } from "@/components/data";
import { StatusBadge } from "@/components/status";
import { Button } from "@/components/ui";
import { dashboardApi, type GameItem, type ServerAction, type ServerItem } from "./api";
import { serverStatus } from "./format";
import { TopicWatch } from "./Live";
import { refreshDashboard } from "./refresh";

/** Only these states get the animated border; the halo is costly, so everything else stays plain. */
function effect(state: string): "running" | "error" | undefined {
	return state === "running" ? "running" : state === "crashed" || state === "failed" ? "error" : undefined;
}

export interface ServerCardProps {
	server: ServerItem;
	game: GameItem | undefined;
}

export function ServerCard({ server, game }: ServerCardProps) {
	const client = useQueryClient();
	const action = useMutation({
		mutationFn: (kind: ServerAction) => dashboardApi.act(server.id, kind),
		onSettled: () => refreshDashboard(client),
	});
	const running = server.actual_state === "running";
	const stopped = server.actual_state === "stopped" || server.actual_state === "crashed" || server.actual_state === "failed";
	const pending = (kind: ServerAction): boolean => action.isPending && action.variables === kind;
	const cover = game?.header_image_url || game?.cover_image_url || "";

	return (
		<>
			<TopicWatch topic={`server:${server.id}`} />
			<EntityCard
				title={
					<Link to="/servers/$serverId" params={{ serverId: server.id }}>
						{server.name}
					</Link>
				}
				subtitle={game?.name ?? "Unknown game"}
				status={<StatusBadge state={serverStatus(server.actual_state)} />}
				media={cover ? <img src={cover} alt="" loading="lazy" referrerPolicy="no-referrer" /> : undefined}
				alertState={effect(server.actual_state)}
				actions={
					stopped || running ? (
						<>
							{stopped ? (
								<Button
									intent="success"
									startIcon={<MdPlayArrow aria-hidden="true" />}
									pending={pending("start")}
									disabled={action.isPending}
									onClick={() => action.mutate("start")}
									aria-label={`Start ${server.name}`}
								>
									Start
								</Button>
							) : null}
							{running ? (
								<>
									<Button
										intent="neutral"
										startIcon={<MdStop aria-hidden="true" />}
										pending={pending("stop")}
										disabled={action.isPending}
										onClick={() => action.mutate("stop")}
										aria-label={`Stop ${server.name}`}
									>
										Stop
									</Button>
									<Button
										intent="neutral"
										startIcon={<MdRefresh aria-hidden="true" />}
										pending={pending("restart")}
										disabled={action.isPending}
										onClick={() => action.mutate("restart")}
										aria-label={`Restart ${server.name}`}
									>
										Restart
									</Button>
								</>
							) : null}
						</>
					) : undefined
				}
			/>
		</>
	);
}
