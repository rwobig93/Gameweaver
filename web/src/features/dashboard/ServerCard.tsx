import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { MdPlayArrow, MdRefresh, MdStop } from "react-icons/md";
import { StatusBadge } from "@/components/status";
import { Button, Tooltip } from "@/components/ui";
import { dashboardApi, type GameItem, type ServerAction, type ServerItem } from "./api";
import classes from "./Dashboard.module.css";
import { serverStatus } from "./format";
import { TopicWatch } from "./Live";
import { refreshDashboard } from "./refresh";

/** Only these states get the animated border; the halo is costly, so everything else stays plain. */
function effect(state: string): string {
	return state === "running" ? "border-status-success" : state === "crashed" || state === "failed" ? "border-status-error" : "";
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
		<li className={`${classes.cardWrap} ${effect(server.actual_state)}`} data-running={running || undefined}>
			<TopicWatch topic={`server:${server.id}`} />
			<div className={`${classes.card} darken-content`}>
				{cover ? <img className={classes.cover} src={cover} alt="" loading="lazy" referrerPolicy="no-referrer" /> : null}
				<div className={classes.cardBody}>
					<div className={classes.cardTitle}>
						<Tooltip content={server.name}>
							<Link to="/servers/$serverId" params={{ serverId: server.id }} className={classes.cardName}>
								{server.name}
							</Link>
						</Tooltip>
						<StatusBadge state={serverStatus(server.actual_state)} />
					</div>
					<span className={classes.cardGame}>{game?.name ?? "Unknown game"}</span>
					<div className={classes.cardActions}>
						{stopped ? (
							<Button
								intent="success"
								variant="filled"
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
									intent="error"
									startIcon={<MdStop aria-hidden="true" />}
									pending={pending("stop")}
									disabled={action.isPending}
									onClick={() => action.mutate("stop")}
									aria-label={`Stop ${server.name}`}
								>
									Stop
								</Button>
								<Button
									intent="warning"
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
					</div>
				</div>
			</div>
		</li>
	);
}
