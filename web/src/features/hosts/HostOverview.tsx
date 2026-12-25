import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { KeyValueList } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { StatusBadge } from "@/components/status";
import { Alert, EmptyState, ErrorState, ProgressBar, Skeleton, Text } from "@/components/ui";
import { formatGiB, percent } from "@/features/dashboard/format";
import { formatRate } from "@/features/metrics/format";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { PUBLIC_HOST_NOTE } from "./AllotmentPanel";
import { type HostDetail, hostsApi } from "./api";
import { formatUptime } from "./format";
import { memoryPercent, memoryText } from "./HostBits";
import { HostMetricsPanel } from "./HostMetricsPanel";
import classes from "./Hosts.module.css";
import { useHostLive } from "./useHostLive";

const SERVER_HREF = (id: string): string => `/servers/${encodeURIComponent(id)}`;

/** Facts, live gauges, the current network rate, history charts and the servers on the host. */
export function HostOverview({ host }: { host: HostDetail }) {
	const online = host.status === "online";
	const live = useHostLive(host.id, online);
	const disks = host.metrics?.disks ?? host.inventory?.disks ?? [];
	const uptime = online && host.metrics ? formatUptime(host.metrics.uptime_secs) : null;

	return (
		<Stack gap="lg">
			<Section title="Details">
				<KeyValueList
					items={[
						{ label: "System", value: `${host.os} ${host.arch}` },
						{ label: "Woven", value: host.woven_version || "unknown" },
						{ label: "Protocol", value: host.protocol ?? "-" },
						{ label: "Uptime", value: uptime ?? "-" },
						{
							label: "Visibility",
							value: (
								<>
									{host.visibility === "public" ? "Public" : "Private"}
									{host.visibility === "public" ? <Text tone="muted">{PUBLIC_HOST_NOTE}</Text> : null}
								</>
							),
						},
					]}
				/>
			</Section>
			<Section title="Now">
				{online ? (
					live ? (
						<>
							<div className={classes.gauges}>
								<div className={classes.gauge}>
									<span>CPU {Math.round(live.cpuPercent)}%</span>
									<ProgressBar label="CPU use" value={live.cpuPercent} />
								</div>
								<div className={classes.gauge}>
									<span>Memory {memoryText(live)}</span>
									<ProgressBar label="Memory use" value={memoryPercent(live)} />
								</div>
								{disks.map((disk) => {
									const used = Math.max(0, disk.total_bytes - disk.free_bytes);
									return (
										<div key={disk.mount} className={classes.gauge}>
											<span>
												Disk {disk.mount}: {formatGiB(used)} of {formatGiB(disk.total_bytes)}
											</span>
											<ProgressBar label={`Disk use of ${disk.mount}`} value={percent(used, disk.total_bytes)} />
										</div>
									);
								})}
							</div>
							<Stack direction="row">
								<span>Network in {formatRate(live.rxBytesPerSec)}</span>
								<span>Network out {formatRate(live.txBytesPerSec)}</span>
							</Stack>
						</>
					) : (
						<Text tone="muted">Waiting for the first sample</Text>
					)
				) : (
					<Alert tone="warning">
						This host is <StatusBadge state={host.status} />. Live values return when Woven connects. History below stays available.
					</Alert>
				)}
			</Section>
			<HostMetricsPanel hostId={host.id} online={online} />
			<HostServers hostId={host.id} />
		</Stack>
	);
}

function HostServers({ hostId }: { hostId: string }) {
	const query = useQuery({ queryKey: queryKeys.hosts.servers(hostId), queryFn: () => hostsApi.servers(hostId) });
	const error = query.isError ? describeError(query.error) : null;
	const servers = query.data ?? [];
	return (
		<Section title="Servers on this host">
			{query.isPending ? (
				<Skeleton shape="block" />
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : servers.length === 0 ? (
				<EmptyState level={3} title="No servers" description="No game server runs on this host yet." />
			) : (
				<ul className={classes.links}>
					{servers.map((server) => (
						<li key={server.id}>
							<Link to={SERVER_HREF(server.id) as never}>{server.name}</Link>
						</li>
					))}
				</ul>
			)}
		</Section>
	);
}
