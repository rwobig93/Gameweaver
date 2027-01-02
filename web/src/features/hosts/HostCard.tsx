import { EntityCard } from "@/components/data";
import { Stack } from "@/components/layout";
import { StatusBadge } from "@/components/status";
import { Text } from "@/components/ui";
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
		<EntityCard
			level={2}
			title={<HostLink host={host} />}
			status={<StatusBadge state={host.status} />}
			subtitle={`${host.os} ${host.arch} - Woven ${host.woven_version || "unknown"}`}
			alertState={online ? undefined : "error"}
			active={online}
		>
			{host.update_available ? (
				<div>
					<UpdateBadge host={host} />
				</div>
			) : null}
			{online ? (
				live ? (
					<Stack gap="sm">
						<div className={classes.donuts}>
							<Donut label="CPU" value={live.cpuPercent} />
							<Donut label="Memory" value={memoryPercent(live)} detail={memoryText(live)} />
						</div>
						<Text size="sm">Network {rateText(live)}</Text>
					</Stack>
				) : (
					<Text tone="muted">Waiting for the first sample</Text>
				)
			) : (
				<Text className={classes.offline} tone="muted" role="status">
					{host.status === "disabled"
						? "Disabled: this host cannot connect"
						: Number.isNaN(lastSeen)
							? "Never connected"
							: `Offline since ${formatDateTime(lastSeen)} (down for ${formatDuration(now() - lastSeen)})`}
				</Text>
			)}
			<Text tone="muted" size="sm">
				{serverCount === undefined ? "Servers: -" : `${serverCount} ${serverCount === 1 ? "server" : "servers"}`}
			</Text>
		</EntityCard>
	);
}
