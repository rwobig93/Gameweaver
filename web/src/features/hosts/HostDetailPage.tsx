import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { StatusBadge } from "@/components/status";
import { Button, ConfirmDestructive, ErrorState, Skeleton, Tabs, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { hostsApi } from "./api";
import { formatUptime } from "./format";
import { UpdateBadge } from "./HostBits";
import { HostDiagnostics } from "./HostDiagnostics";
import { HostOverview } from "./HostOverview";
import { HostPermissions } from "./HostPermissions";
import classes from "./Hosts.module.css";
import { HostUpdateSlot } from "./HostUpdateSlot";
import { InventoryTabs } from "./InventoryTabs";
import { PortRangesEditor } from "./PortRangesEditor";

export interface HostDetailPageProps {
	hostId: string;
	/** Called after the host was deleted. */
	onDeleted?: () => void;
}

/** One host: header with actions and tabs for overview, inventory, ports, permissions and diagnostics. */
export function HostDetailPage({ hostId, onDeleted }: HostDetailPageProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const host = useQuery({ queryKey: queryKeys.hosts.detail(hostId), queryFn: () => hostsApi.get(hostId) });
	const online = host.data?.status === "online";
	useTopic(`host:${hostId}`, (payload) => {
		if (payload.type === "host_presence") {
			void client.invalidateQueries({ queryKey: queryKeys.hosts.all() });
		}
	});

	const failed = (title: string) => (error: unknown) => {
		const described = describeError(error);
		toast({ title, description: described.message, tone: "error", ...(described.requestId ? { copyText: described.requestId } : {}) });
	};
	const refresh = () => void client.invalidateQueries({ queryKey: queryKeys.hosts.all() });
	const disable = useMutation({
		mutationFn: () => hostsApi.disable(hostId),
		onSuccess: () => {
			refresh();
			toast({ title: "Host disabled", tone: "success" });
		},
		onError: (error) => {
			failed("Could not disable the host")(error);
			throw error;
		},
	});
	const remove = useMutation({
		mutationFn: () => hostsApi.remove(hostId),
		onSuccess: () => {
			client.removeQueries({ queryKey: queryKeys.hosts.detail(hostId) });
			void client.invalidateQueries({ queryKey: queryKeys.hosts.lists() });
			onDeleted?.();
		},
		onError: (error) => {
			failed("Could not delete the host")(error);
			throw error;
		},
	});

	if (host.isPending) {
		return (
			<div role="status" aria-label="Loading host">
				<Skeleton shape="block" />
				<Skeleton shape="block" />
			</div>
		);
	}
	if (host.isError) {
		const error = describeError(host.error);
		const missing = host.error instanceof ApiError && host.error.status === 404;
		return (
			<ErrorState
				message={missing ? "This host does not exist or you cannot see it." : error.message}
				{...(error.requestId ? { requestId: error.requestId } : {})}
				onRetry={() => void host.refetch()}
			/>
		);
	}

	const data = host.data;
	const uptime = online && data.metrics ? formatUptime(data.metrics.uptime_secs) : null;

	return (
		<div className={classes.stack}>
			<header className={classes.stack}>
				<div className={classes.heading}>
					<h1>{data.name}</h1>
					<StatusBadge state={data.status} />
					<HostUpdateSlot host={data} />
					{data.enabled ? (
						<ConfirmDestructive
							trigger={<Button intent="warning">Disable</Button>}
							targetName={data.name}
							verb="Disable"
							consequences="Its certificates are revoked and its connection is closed. A disabled host cannot reconnect and must be enrolled again with a new token."
							onConfirm={() => disable.mutateAsync()}
						/>
					) : null}
					<ConfirmDestructive
						trigger={<Button intent="error">Delete</Button>}
						targetName={data.name}
						verb="Delete"
						requireTyping
						consequences="The host and the grants on it are removed and its certificates are revoked. Game servers on it are no longer managed."
						onConfirm={() => remove.mutateAsync()}
					/>
				</div>
				<dl className={classes.facts}>
					<dt>Woven</dt>
					<dd>
						{data.woven_version || "unknown"} <UpdateBadge host={data} />
					</dd>
					<dt>Protocol</dt>
					<dd>{data.protocol ?? "-"}</dd>
					<dt>Uptime</dt>
					<dd>{uptime ?? "-"}</dd>
					<dt>System</dt>
					<dd>
						{data.os} {data.arch}
					</dd>
				</dl>
			</header>
			<Tabs
				label="Host sections"
				tabs={[
					{ value: "overview", label: "Overview", content: <HostOverview host={data} /> },
					{ value: "inventory", label: "Inventory", content: <InventoryTabs host={data} /> },
					{ value: "ports", label: "Ports", content: <PortRangesEditor host={data} /> },
					{ value: "permissions", label: "Permissions", content: <HostPermissions hostId={data.id} /> },
					{ value: "diagnostics", label: "Diagnostics", content: <HostDiagnostics host={data} /> },
				]}
			/>
		</div>
	);
}
