import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { StatusBadge } from "@/components/status";
import { EmptyState, ErrorState, ProgressBar, SectionHeader, Skeleton } from "@/components/ui";
import { formatGiB, percent } from "@/features/dashboard/format";
import { formatRate } from "@/features/metrics/format";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type HostDetail, hostsApi } from "./api";
import { memoryPercent, memoryText } from "./HostBits";
import { HostMetricsPanel } from "./HostMetricsPanel";
import classes from "./Hosts.module.css";
import { useHostLive } from "./useHostLive";

const SERVER_HREF = (id: string): string => `/servers/${encodeURIComponent(id)}`;

/** Live gauges, the current network rate, history charts and the servers on the host. */
export function HostOverview({ host }: { host: HostDetail }) {
	const online = host.status === "online";
	const live = useHostLive(host.id, online);
	const disks = host.metrics?.disks ?? host.inventory?.disks ?? [];

	return (
		<div className={classes.stack}>
			<section aria-label="Now" className={classes.stack}>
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
							<p className={classes.rate}>
								<span>Network in {formatRate(live.rxBytesPerSec)}</span>
								<span>Network out {formatRate(live.txBytesPerSec)}</span>
							</p>
						</>
					) : (
						<p className={classes.muted}>Waiting for the first sample</p>
					)
				) : (
					<p className={classes.offline} role="status">
						This host is <StatusBadge state={host.status} />. Live values return when Woven connects. History below stays available.
					</p>
				)}
			</section>
			<HostMetricsPanel hostId={host.id} online={online} />
			<HostServers hostId={host.id} />
		</div>
	);
}

function HostServers({ hostId }: { hostId: string }) {
	const query = useQuery({ queryKey: queryKeys.hosts.servers(hostId), queryFn: () => hostsApi.servers(hostId) });
	const error = query.isError ? describeError(query.error) : null;
	const servers = query.data ?? [];
	return (
		<section aria-label="Servers on this host">
			<SectionHeader title="Servers on this host" />
			{query.isPending ? (
				<Skeleton shape="block" />
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : servers.length === 0 ? (
				<EmptyState title="No servers" description="No game server runs on this host yet." />
			) : (
				<ul>
					{servers.map((server) => (
						<li key={server.id}>
							<Link to={SERVER_HREF(server.id) as never}>{server.name}</Link>
						</li>
					))}
				</ul>
			)}
		</section>
	);
}
