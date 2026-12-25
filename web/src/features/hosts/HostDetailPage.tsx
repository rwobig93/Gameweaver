import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { PageHeader, PageLayout, Stack } from "@/components/layout";
import { StatusBadge } from "@/components/status";
import { Card, ErrorState, Skeleton, Tabs, useToast } from "@/components/ui";
import { WatchToggle } from "@/features/notifications";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { AllotmentPanel } from "./AllotmentPanel";
import { HOST_VERBS, useHostAccess } from "./access";
import { type HostDetail, hostsApi } from "./api";
import { HostDangerZone } from "./HostDangerZone";
import { HostDiagnostics } from "./HostDiagnostics";
import { HostInventory } from "./HostInventory";
import { HostOverview } from "./HostOverview";
import { HostPermissions } from "./HostPermissions";
import { HostUpdateSlot } from "./HostUpdateSlot";
import { HostWarnings } from "./HostWarnings";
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
			<PageLayout>
				<Card role="status" aria-label="Loading host">
					<Stack>
						<Skeleton shape="block" />
						<Skeleton shape="block" />
					</Stack>
				</Card>
			</PageLayout>
		);
	}
	if (host.isError) {
		const error = describeError(host.error);
		const missing = host.error instanceof ApiError && host.error.status === 404;
		return (
			<PageLayout>
				<ErrorState
					message={missing ? "This host does not exist or you cannot see it." : error.message}
					{...(error.requestId ? { requestId: error.requestId } : {})}
					onRetry={() => void host.refetch()}
				/>
			</PageLayout>
		);
	}

	const data = host.data;

	return (
		<PageLayout>
			<HostHeader host={data} canManage={canManage} />
			<HostWarnings host={data} />
			<Tabs
				label="Host sections"
				tabs={[
					{
						value: "overview",
						label: "Overview",
						content: (
							<Stack gap="lg">
								<HostOverview host={data} />
								{canManage ? (
									<HostDangerZone host={data} onDisable={() => disable.mutateAsync()} onDelete={() => remove.mutateAsync()} />
								) : null}
							</Stack>
						),
					},
					{ value: "inventory", label: "Inventory", content: <HostInventory host={data} /> },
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
		</PageLayout>
	);
}

function HostHeader({ host, canManage }: { host: HostDetail; canManage: boolean }) {
	const breadcrumbs = useBreadcrumbs();
	return (
		<PageHeader
			title={host.name}
			breadcrumbs={breadcrumbs}
			meta={<StatusBadge state={host.status} />}
			actions={
				<>
					<WatchToggle kind="hosts" id={host.id} name={host.name} />
					{canManage ? <RenameHostDialog host={host} /> : null}
					<HostUpdateSlot host={host} />
				</>
			}
		/>
	);
}
