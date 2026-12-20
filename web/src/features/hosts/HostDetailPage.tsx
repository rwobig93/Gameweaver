import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { StatusBadge } from "@/components/status";
import { Button, ConfirmDestructive, ErrorState, Skeleton, Tabs, useToast } from "@/components/ui";
import { WatchToggle } from "@/features/notifications";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { AllotmentPanel, PUBLIC_HOST_NOTE } from "./AllotmentPanel";
import { HOST_VERBS, useHostAccess } from "./access";
import { hostsApi } from "./api";
import { formatUptime } from "./format";
import { UpdateBadge } from "./HostBits";
import { HostDiagnostics } from "./HostDiagnostics";
import { HostOverview } from "./HostOverview";
import { HostPermissions } from "./HostPermissions";
import classes from "./Hosts.module.css";
import { HostUpdateSlot } from "./HostUpdateSlot";
import { HostWarnings } from "./HostWarnings";
import { InventoryTabs } from "./InventoryTabs";
import { PortRangesEditor } from "./PortRangesEditor";
import { RenameHostDialog } from "./RenameHostDialog";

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
	const access = useHostAccess(hostId);
	const canManage = access.can(HOST_VERBS.manage);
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
					<WatchToggle kind="hosts" id={data.id} name={data.name} />
					{canManage ? <RenameHostDialog host={data} /> : null}
					{data.enabled && canManage ? (
						<ConfirmDestructive
							trigger={<Button intent="warning">Disable</Button>}
							targetName={data.name}
							verb="Disable"
							consequences="Its certificates are revoked and its connection is closed. A disabled host cannot reconnect and must be enrolled again with a new token."
							onConfirm={() => disable.mutateAsync()}
						/>
					) : null}
					{canManage ? (
						<ConfirmDestructive
							trigger={<Button intent="error">Delete</Button>}
							targetName={data.name}
							verb="Delete"
							requireTyping
							consequences="The host and the grants on it are removed and its certificates are revoked. Game servers on it are no longer managed."
							onConfirm={() => remove.mutateAsync()}
						/>
					) : null}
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
					<dt>Visibility</dt>
					<dd>
						{data.visibility === "public" ? "Public" : "Private"}
						{data.visibility === "public" ? <span className={classes.muted}>. {PUBLIC_HOST_NOTE}</span> : null}
					</dd>
				</dl>
			</header>
			<HostWarnings host={data} />
			<Tabs
				label="Host sections"
				tabs={[
					{ value: "overview", label: "Overview", content: <HostOverview host={data} /> },
					{ value: "inventory", label: "Inventory", content: <InventoryTabs host={data} /> },
					{ value: "ports", label: "Ports", content: <PortRangesEditor host={data} canEdit={canManage} /> },
					{ value: "sharing", label: "Sharing and limits", content: <AllotmentPanel hostId={data.id} /> },
					{
						value: "permissions",
						label: "Permissions",
						content: <HostPermissions hostId={data.id} canManage={access.can(HOST_VERBS.permissions)} />,
					},
					{ value: "diagnostics", label: "Diagnostics", content: <HostDiagnostics host={data} /> },
				]}
			/>
		</div>
	);
}
