import { StatusBadge } from "@/components/status";
import { Card } from "@/components/ui";
import { formatDuration } from "@/features/dashboard/format";
import { formatDateTime } from "@/lib/format/dateTime";
import type { HostSummary } from "./api";
import { Donut } from "./Donut";
import { HostLink, memoryPercent, memoryText, rateText, UpdateBadge } from "./HostBits";
import classes from "./Hosts.module.css";
import { useHostLive } from "./useHostLive";

export interface HostCardProps {
	host: HostSummary;
	serverCount: number | undefined;
	/** Clock for the offline text; tests pass a fixed one. */
	now?: () => number;
}

/** A host as a card with CPU and memory rings and an offline notice. */
export function HostCard({ host, serverCount, now = Date.now }: HostCardProps) {
	const online = host.status === "online";
	const live = useHostLive(host.id, online);
	const lastSeen = host.last_seen_at ? Date.parse(host.last_seen_at) : Number.NaN;

	return (
		<li>
			<Card className={`${classes.card} ${online ? "" : "border-status-error"}`}>
				<div className={classes.cardTitle}>
					<span className={classes.cardName}>
						<HostLink host={host} />
					</span>
					<StatusBadge state={host.status} />
				</div>
				<div className={classes.row}>
					<span className={classes.muted}>
						{host.os} {host.arch}
					</span>
					<span className={classes.muted}>Woven {host.woven_version || "unknown"}</span>
					<UpdateBadge host={host} />
				</div>
				{online ? (
					live ? (
						<>
							<div className={classes.donuts}>
								<Donut label="CPU" value={live.cpuPercent} />
								<Donut label="Memory" value={memoryPercent(live)} detail={memoryText(live)} />
							</div>
							<span>Network {rateText(live)}</span>
						</>
					) : (
						<span className={classes.muted}>Waiting for the first sample</span>
					)
				) : (
					<p className={classes.offline} role="status">
						{host.status === "disabled"
							? "Disabled: this host cannot connect"
							: Number.isNaN(lastSeen)
								? "Never connected"
								: `Offline since ${formatDateTime(lastSeen)} (down for ${formatDuration(now() - lastSeen)})`}
					</p>
				)}
				<span className={classes.muted}>{serverCount === undefined ? "Servers: -" : `${serverCount} ${serverCount === 1 ? "server" : "servers"}`}</span>
			</Card>
		</li>
	);
}
