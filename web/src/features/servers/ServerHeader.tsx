import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { MdCloudDownload, MdDelete, MdEdit, MdOpenInNew, MdPlayArrow, MdRefresh, MdStar, MdStarBorder, MdStop, MdSwapHoriz } from "react-icons/md";
import { type OverflowItem, OverflowMenu, PageHeader } from "@/components/layout";
import { GameName, StatusBadge } from "@/components/status";
import { Alert, Badge, Button, ConfirmDestructive, CopyButton, GameArt, Text } from "@/components/ui";
import { describeReason, serverStatus } from "@/features/dashboard/format";
import type { HostDetail } from "@/features/hosts/api";
import { WatchToggle } from "@/features/notifications";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import type { Game, LifecycleAction, Server } from "./api";
import { degradedSteps, hostAddress, hostPort, isRunning, isStopped, steamConnectUrl, TRANSITIONAL } from "./connect";
import { type ServerAccess, VERBS } from "./permissions";
import classes from "./Servers.module.css";

export interface ServerHeaderProps {
	server: Server;
	game: Game | undefined;
	host: HostDetail | undefined;
	players: number | null;
	access: ServerAccess;
	pending: LifecycleAction | null;
	onAct: (action: LifecycleAction) => void;
	/** Opens the update pre-flight; offered when a newer version is known. */
	onUpdate: () => void;
	updateAvailable: boolean;
	/** Edit mode is on; its Save button is then the primary action of the page. */
	editing: boolean;
	onEdit: () => void;
	onFavorite: (favorite: boolean) => void;
	/** Leave out when the viewer may not hand the server on. */
	onTransfer?: (() => void) | undefined;
	onDelete: () => void;
}

/** Name, live status with its reason, the lifecycle controls and the connect details. */
export function ServerHeader({
	server,
	game,
	host,
	players,
	access,
	pending,
	onAct,
	onUpdate,
	updateAvailable,
	editing,
	onEdit,
	onFavorite,
	onTransfer,
	onDelete,
}: ServerHeaderProps) {
	const breadcrumbs = useBreadcrumbs();
	const [confirmKill, setConfirmKill] = useState(false);
	const status = serverStatus(server.actual_state);
	const transitional = TRANSITIONAL.has(server.actual_state);
	const busy = pending !== null;
	const address = hostAddress(host);
	const port = server.ports.game;
	const connect = address && port !== null ? hostPort(address, port) : null;
	const steam = steamConnectUrl(game, address, port);
	const degraded = server.degraded_steps.length > 0 ? server.degraded_steps : degradedSteps(server.state_reason);
	const reason = degraded.length === 0 ? describeReason(server.state_reason) : null;
	const canStart = access.can(VERBS.start);
	const canStop = access.can(VERBS.stop);
	const killable = ["starting", "running", "stopping", "stalled"].includes(server.actual_state);
	const main = editing ? "outlined" : "filled";

	const overflow: OverflowItem[] = [
		{
			id: "favorite",
			label: server.favorite ? "Remove from favourites" : "Add to favourites",
			icon: server.favorite ? <MdStar /> : <MdStarBorder />,
			onSelect: () => onFavorite(!server.favorite),
		},
		...(onTransfer ? [{ id: "owner", label: "Transfer ownership", icon: <MdSwapHoriz />, onSelect: onTransfer }] : []),
		...(killable && !access.hidden(VERBS.stop)
			? [
					{
						id: "kill",
						label: "Kill process",
						danger: true,
						disabledReason: canStop ? undefined : access.reason(VERBS.stop),
						onSelect: () => setConfirmKill(true),
					},
				]
			: []),
		...(access.can(VERBS.delete) ? [{ id: "delete", label: "Delete server", icon: <MdDelete />, danger: true, onSelect: onDelete }] : []),
	];

	return (
		<>
			<PageHeader
				title={server.name}
				breadcrumbs={breadcrumbs}
				media={<GameArt kind="header" src={game?.header_image.url} />}
				meta={
					<>
						<span role="status" aria-live="polite">
							<StatusBadge state={status} />
							<span className="gw-sr-only">{reason ? `, ${reason}` : ""}</span>
						</span>
						{reason ? (
							<Text as="span" tone="muted" size="sm">
								{reason}
							</Text>
						) : null}
						{server.deleting ? <Badge tone="warning">Being deleted</Badge> : null}
						{transitional ? (
							<Text as="span" tone="muted" size="sm">
								Working, this page updates by itself
							</Text>
						) : null}
					</>
				}
				actions={
					<>
						<WatchToggle kind="servers" id={server.id} name={server.name} />
						{!editing && !access.hidden(VERBS.edit) ? (
							<Button
								intent="neutral"
								startIcon={<MdEdit aria-hidden="true" />}
								disabled={!access.can(VERBS.edit)}
								title={access.can(VERBS.edit) ? undefined : access.reason(VERBS.edit)}
								onClick={onEdit}
							>
								Edit
							</Button>
						) : null}
						{updateAvailable && !access.hidden(VERBS.edit) ? (
							<Button intent="warning" startIcon={<MdCloudDownload aria-hidden="true" />} onClick={onUpdate} disabled={!access.can(VERBS.edit)}>
								Update available
							</Button>
						) : null}
						{(server.actual_state === "starting" || isRunning(server) || server.actual_state === "stalled" || server.actual_state === "stopping") &&
						!access.hidden(VERBS.stop) ? (
							<Button
								intent="neutral"
								startIcon={<MdStop aria-hidden="true" />}
								pending={pending === "stop"}
								disabled={busy || !canStop || server.actual_state === "stopping"}
								title={canStop ? undefined : access.reason(VERBS.stop)}
								onClick={() => onAct("stop")}
							>
								Stop
							</Button>
						) : null}
						{(isRunning(server) || server.actual_state === "stalled") && !access.hidden(VERBS.start) && !access.hidden(VERBS.stop) ? (
							<Button
								intent="neutral"
								startIcon={<MdRefresh aria-hidden="true" />}
								pending={pending === "restart"}
								disabled={busy || !canStart || !canStop}
								title={canStart && canStop ? undefined : access.reason(`${VERBS.start} and ${VERBS.stop}`)}
								onClick={() => onAct("restart")}
							>
								Restart
							</Button>
						) : null}
						{server.actual_state === "not_installed" && !access.hidden(VERBS.edit) ? (
							<Button
								variant={main}
								startIcon={<MdCloudDownload aria-hidden="true" />}
								onClick={onUpdate}
								disabled={!access.can(VERBS.edit)}
								title={access.can(VERBS.edit) ? undefined : access.reason(VERBS.edit)}
							>
								Install
							</Button>
						) : null}
						{isStopped(server) && !access.hidden(VERBS.start) ? (
							<Button
								variant={main}
								intent="success"
								startIcon={<MdPlayArrow aria-hidden="true" />}
								pending={pending === "start"}
								disabled={busy || !canStart}
								title={canStart ? undefined : access.reason(VERBS.start)}
								onClick={() => onAct("start")}
							>
								Start
							</Button>
						) : null}
						<OverflowMenu label="More server actions" items={overflow} />
					</>
				}
			>
				<dl className={classes.facts}>
					<div>
						<dt>Game</dt>
						<dd>{game ? <GameName game={game} /> : "Unknown game"}</dd>
					</div>
					<div>
						<dt>Host</dt>
						<dd>
							<Link to="/hosts/$hostId" params={{ hostId: server.host_id }}>
								{host?.name ?? "Host"}
							</Link>
						</dd>
					</div>
					<div>
						<dt>Players</dt>
						<dd>
							{isRunning(server) && players !== null
								? `${players}${server.max_players ? ` of ${server.max_players}` : ""}`
								: server.max_players
									? `Limit ${server.max_players}`
									: "-"}
						</dd>
					</div>
					<div>
						<dt>Connect</dt>
						<dd>
							{connect ? (
								<span className={classes.connect}>
									<code>{connect}</code>
									<CopyButton text={connect} label="Copy address" />
									{steam ? (
										<a href={steam} aria-label={`Connect with Steam to ${connect}`}>
											Connect with Steam <MdOpenInNew aria-hidden="true" />
										</a>
									) : null}
								</span>
							) : (
								"-"
							)}
						</dd>
					</div>
				</dl>
			</PageHeader>
			{degraded.length > 0 ? <Alert tone="warning">Degraded: {degraded.join(", ")} is not running. The main process still is.</Alert> : null}
			<ConfirmDestructive
				open={confirmKill}
				onOpenChange={setConfirmKill}
				targetName={server.name}
				verb="Kill"
				consequences="The game process is ended at once without saving. Once the kill is sent it cannot be cancelled, and unsaved game progress is lost."
				onConfirm={() => onAct("kill")}
			/>
		</>
	);
}
