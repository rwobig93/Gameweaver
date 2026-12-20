import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { MdCloudDownload, MdOpenInNew, MdPlayArrow, MdRefresh, MdStop, MdWarning } from "react-icons/md";
import { OverflowMenu } from "@/components/layout";
import { StatusBadge } from "@/components/status";
import { Badge, Button, ConfirmDestructive, CopyButton } from "@/components/ui";
import { serverStatus } from "@/features/dashboard/format";
import type { HostDetail } from "@/features/hosts/api";
import { WatchToggle } from "@/features/notifications";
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
}

/** Name, game, host, live status with its reason, players, connect details and the lifecycle controls. */
export function ServerHeader({ server, game, host, players, access, pending, onAct, onUpdate, updateAvailable }: ServerHeaderProps) {
	const [confirmKill, setConfirmKill] = useState(false);
	const status = serverStatus(server.actual_state);
	const transitional = TRANSITIONAL.has(server.actual_state);
	const busy = pending !== null;
	const address = hostAddress(host);
	const port = server.ports.game;
	const connect = address && port !== null ? hostPort(address, port) : null;
	const steam = steamConnectUrl(game, address, port);
	const degraded = server.degraded_steps.length > 0 ? server.degraded_steps : degradedSteps(server.state_reason);
	const canStart = access.can(VERBS.start);
	const canStop = access.can(VERBS.stop);
	const killable = ["starting", "running", "stopping", "stalled"].includes(server.actual_state);

	return (
		<header className={classes.header}>
			<div className={classes.heading}>
				<h1>{server.name}</h1>
				<span role="status" aria-live="polite">
					<StatusBadge state={status} />
					<span className="gw-sr-only">{server.state_reason ? `, ${server.state_reason}` : ""}</span>
				</span>
				{server.state_reason && degraded.length === 0 ? <span className={classes.muted}>{server.state_reason}</span> : null}
				{server.deleting ? <Badge tone="warning">Being deleted</Badge> : null}
				<WatchToggle kind="servers" id={server.id} name={server.name} />
				{updateAvailable && !access.hidden(VERBS.edit) ? (
					<Button intent="warning" startIcon={<MdCloudDownload aria-hidden="true" />} onClick={onUpdate} disabled={!access.can(VERBS.edit)}>
						Update available
					</Button>
				) : null}
			</div>
			{degraded.length > 0 ? (
				<p className={classes.banner} role="status">
					<MdWarning aria-hidden="true" /> Degraded: {degraded.join(", ")} is not running. The main process still is.
				</p>
			) : null}
			<dl className={classes.facts}>
				<dt>Game</dt>
				<dd>{game?.name ?? "Unknown game"}</dd>
				<dt>Host</dt>
				<dd>
					<Link to="/hosts/$hostId" params={{ hostId: server.host_id }}>
						{host?.name ?? "Host"}
					</Link>
				</dd>
				<dt>Players</dt>
				<dd>
					{isRunning(server) && players !== null
						? `${players}${server.max_players ? ` of ${server.max_players}` : ""}`
						: server.max_players
							? `Limit ${server.max_players}`
							: "-"}
				</dd>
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
			</dl>
			<div className={classes.controls}>
				{server.actual_state === "not_installed" && !access.hidden(VERBS.edit) ? (
					<Button
						variant="filled"
						intent="primary"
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
						variant="filled"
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
				{(server.actual_state === "starting" || isRunning(server) || server.actual_state === "stalled" || server.actual_state === "stopping") &&
				!access.hidden(VERBS.stop) ? (
					<Button
						intent="error"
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
						intent="warning"
						startIcon={<MdRefresh aria-hidden="true" />}
						pending={pending === "restart"}
						disabled={busy || !canStart || !canStop}
						title={canStart && canStop ? undefined : access.reason(`${VERBS.start} and ${VERBS.stop}`)}
						onClick={() => onAct("restart")}
					>
						Restart
					</Button>
				) : null}
				{transitional ? <span className={classes.muted}>Working, this page updates by itself</span> : null}
				{killable && !access.hidden(VERBS.stop) ? (
					<OverflowMenu
						label="More server actions"
						items={[
							{
								id: "kill",
								label: "Kill process",
								danger: true,
								disabledReason: canStop ? undefined : access.reason(VERBS.stop),
								onSelect: () => setConfirmKill(true),
							},
						]}
					/>
				) : null}
			</div>
			<ConfirmDestructive
				open={confirmKill}
				onOpenChange={setConfirmKill}
				targetName={server.name}
				verb="Kill"
				consequences="The game process is ended at once without saving. Once the kill is sent it cannot be cancelled, and unsaved game progress is lost."
				onConfirm={() => onAct("kill")}
			/>
		</header>
	);
}
