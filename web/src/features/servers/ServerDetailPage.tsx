import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdDelete, MdEdit, MdSave, MdStar, MdStarBorder, MdSwapHoriz } from "react-icons/md";
import { z } from "zod";
import { CARD_QUERY } from "@/components/data";
import { FloatingToolbar, type OverflowItem, OverflowMenu } from "@/components/layout";
import { AlertDialog, Button, ErrorState, Skeleton, Tabs, useToast } from "@/components/ui";
import { ConsoleView, LogViewer } from "@/features/console";
import { hostsApi } from "@/features/hosts/api";
import { MetricsPanel } from "@/features/metrics";
import { SchedulesPanel } from "@/features/schedules";
import { useMediaQuery } from "@/features/theme/mediaStore";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { serversApi } from "./api";
import { DeleteServerDialog } from "./DeleteServerDialog";
import { EditGuard } from "./EditGuard";
import { consoleSteps } from "./launchSteps";
import { useFailureToast } from "./notify";
import { OwnershipDialog } from "./OwnershipDialog";
import { useServerAccess, VERBS, type Viewer } from "./permissions";
import { ServerHeader } from "./ServerHeader";
import classes from "./Servers.module.css";
import { ActivityTab } from "./tabs/ActivityTab";
import { BackupsTab } from "./tabs/BackupsTab";
import { ConfigTab } from "./tabs/ConfigTab";
import { FilesTab } from "./tabs/FilesTab";
import { ModsTab } from "./tabs/ModsTab";
import { OverviewTab } from "./tabs/OverviewTab";
import { PermissionsTab } from "./tabs/PermissionsTab";
import { UpdateDialog } from "./UpdateDialog";
import { useServerActions } from "./useServerActions";
import { useServerDraft } from "./useServerDraft";
import { useServerLive } from "./useServerLive";

export const SERVER_TABS = ["overview", "console", "config", "files", "backups", "mods", "metrics", "logs", "activity", "schedules", "permissions"] as const;
export type ServerTab = (typeof SERVER_TABS)[number];

/** Search params of the detail route; an unknown tab falls back to the overview. */
export const serverSearchSchema = z.object({ tab: z.enum(SERVER_TABS).catch("overview") });

export interface ServerDetailPageProps {
	serverId: string;
	tab: ServerTab;
	onTabChange: (tab: ServerTab) => void;
	viewer: Viewer;
	/** Called once the server is gone: after a delete, or when another session removed it. */
	onGone: () => void;
}

/** One server: live status and controls, a floating action toolbar and URL-backed tabs. */
export function ServerDetailPage({ serverId, tab, onTabChange, viewer, onGone }: ServerDetailPageProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const narrow = useMediaQuery(CARD_QUERY);
	const { server, query, players } = useServerLive(serverId, onGone);
	const summary = useQuery({
		queryKey: queryKeys.servers.permissions(serverId),
		queryFn: () => serversApi.permissions(serverId),
		enabled: Boolean(server),
		retry: false,
	});
	const access = useServerAccess(viewer, server?.owner_id, summary.isError ? null : summary.data);
	const actions = useServerActions(serverId, access);
	const draft = useServerDraft(server, access);
	const [filesDirty, setFilesDirty] = useState(false);
	const [pendingTab, setPendingTab] = useState<ServerTab | null>(null);
	const [updating, setUpdating] = useState(false);
	const [deleting, setDeleting] = useState(false);
	const [transferring, setTransferring] = useState(false);

	const game = useQuery({
		queryKey: queryKeys.servers.game(server?.game_id ?? ""),
		queryFn: () => serversApi.game(server?.game_id ?? ""),
		enabled: Boolean(server),
		retry: false,
	});
	const host = useQuery({
		queryKey: queryKeys.hosts.detail(server?.host_id ?? ""),
		queryFn: () => hostsApi.get(server?.host_id ?? ""),
		enabled: Boolean(server),
		retry: false,
	});
	const config = useQuery({
		queryKey: queryKeys.servers.config(serverId),
		queryFn: () => serversApi.effectiveConfig(serverId),
		enabled: Boolean(server),
		retry: false,
	});

	const favorite = useMutation({
		mutationFn: (next: boolean) => serversApi.setFavorite(serverId, next),
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.servers.detail(serverId) });
			void client.invalidateQueries({ queryKey: queryKeys.dashboard.all() });
		},
		onError: (error) => fail("Could not change the favourite", error),
	});
	const remove = useMutation({
		mutationFn: (deleteBackups: boolean) => serversApi.remove(serverId, deleteBackups),
		onSuccess: () => {
			toast({ title: "Server is being deleted", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.lists() });
			void client.invalidateQueries({ queryKey: queryKeys.dashboard.all() });
			onGone();
		},
		onError: (error) => {
			access.report(VERBS.delete, error);
			fail("Could not delete the server", error);
			throw error;
		},
	});

	if (query.isPending) {
		return (
			<div role="status" aria-label="Loading server">
				<Skeleton shape="block" />
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError || !server) {
		const error = describeError(query.error);
		const missing = query.error instanceof ApiError && query.error.status === 404;
		return (
			<ErrorState
				message={missing ? "This server does not exist or you cannot see it." : error.message}
				{...(error.requestId ? { requestId: error.requestId } : {})}
				onRetry={() => void query.refetch()}
				retryPending={query.isFetching}
			/>
		);
	}

	const gameData = game.data;
	const hostData = host.data;
	const isOwnerOrAdmin = viewer.admin || server.owner_id === viewer.userId;
	const updateAvailable =
		server.actual_state !== "not_installed" &&
		Boolean(gameData?.latest_version) &&
		Boolean(server.build_version) &&
		gameData?.latest_version !== server.build_version;
	const canWriteFiles = access.can(VERBS.filesWrite);
	const hostOffline = hostData !== undefined && hostData.status !== "online";

	const goTo = (next: ServerTab): void => {
		if (next === tab) {
			return;
		}
		if (filesDirty) {
			setPendingTab(next);
		} else {
			onTabChange(next);
		}
	};

	const overflow: OverflowItem[] = narrow
		? [
				{
					id: "favorite",
					label: server.favorite ? "Remove from favourites" : "Add to favourites",
					icon: server.favorite ? <MdStar /> : <MdStarBorder />,
					onSelect: () => favorite.mutate(!server.favorite),
				},
				...(isOwnerOrAdmin ? [{ id: "owner", label: "Transfer ownership", icon: <MdSwapHoriz />, onSelect: () => setTransferring(true) }] : []),
				...(access.can(VERBS.delete)
					? [{ id: "delete", label: "Delete server", icon: <MdDelete />, danger: true, onSelect: () => setDeleting(true) }]
					: []),
			]
		: [];

	const tabs = [
		{
			value: "overview",
			label: "Overview",
			content: <OverviewTab server={server} game={gameData} hostName={hostData?.name} access={access} onUpdate={() => setUpdating(true)} />,
		},
		...(access.can(VERBS.consoleRead)
			? [
					{
						value: "console",
						label: "Console",
						content: (
							<ConsoleView
								serverId={serverId}
								serverName={server.name}
								running={server.actual_state === "running"}
								canWrite={access.can(VERBS.consoleWrite)}
								rconAvailable={server.ports.rcon !== null && server.rcon_password_set}
								steps={consoleSteps(config.data?.resolved, hostData?.os)}
							/>
						),
					},
				]
			: []),
		{ value: "config", label: "Config", content: <ConfigTab server={server} draft={draft} access={access} /> },
		...(access.can(VERBS.filesRead)
			? [{ value: "files", label: "Files", content: <FilesTab serverId={serverId} canWrite={canWriteFiles} onDirtyChange={setFilesDirty} /> }]
			: []),
		...(access.can(VERBS.backup) ? [{ value: "backups", label: "Backups", content: <BackupsTab server={server} canWrite /> }] : []),
		{ value: "mods", label: "Mods", content: <ModsTab server={server} canWrite={canWriteFiles} /> },
		{ value: "metrics", label: "Metrics", content: <MetricsPanel serverId={serverId} /> },
		...(access.can(VERBS.consoleRead) || access.can(VERBS.filesRead)
			? [{ value: "logs", label: "Logs", content: <LogViewer serverId={serverId} serverName={server.name} /> }]
			: []),
		{ value: "activity", label: "Activity", content: <ActivityTab serverId={serverId} /> },
		{ value: "schedules", label: "Schedules", content: <SchedulesPanel serverId={serverId} canEdit={access.can(VERBS.edit)} /> },
		...(access.hidden(VERBS.permissions)
			? []
			: [{ value: "permissions", label: "Permissions", content: <PermissionsTab serverId={serverId} canManage={access.can(VERBS.permissions)} /> }]),
	];
	const current = tabs.some((item) => item.value === tab) ? tab : "overview";

	return (
		<div className={classes.stack}>
			<EditGuard dirty={draft.dirty || filesDirty} />
			<ServerHeader
				server={server}
				game={gameData}
				host={hostData}
				players={players}
				access={access}
				pending={actions.pending}
				onAct={actions.act}
				onUpdate={() => setUpdating(true)}
				updateAvailable={updateAvailable}
			/>
			{hostOffline ? (
				<p className={classes.banner} role="status">
					The host is {hostData.status}. Commands wait until it reconnects, and the state shown may be out of date.
				</p>
			) : null}
			<FloatingToolbar
				label="Server actions"
				end={
					narrow ? (
						<OverflowMenu label="More page actions" items={overflow} />
					) : (
						<>
							<Button
								intent="secondary"
								aria-pressed={server.favorite}
								startIcon={server.favorite ? <MdStar aria-hidden="true" /> : <MdStarBorder aria-hidden="true" />}
								pending={favorite.isPending}
								onClick={() => favorite.mutate(!server.favorite)}
							>
								Favourite
							</Button>
							{isOwnerOrAdmin ? (
								<Button intent="secondary" startIcon={<MdSwapHoriz aria-hidden="true" />} onClick={() => setTransferring(true)}>
									Ownership
								</Button>
							) : null}
							{access.can(VERBS.delete) ? (
								<Button intent="error" startIcon={<MdDelete aria-hidden="true" />} onClick={() => setDeleting(true)}>
									Delete
								</Button>
							) : null}
						</>
					)
				}
			>
				{draft.editing ? (
					<>
						<Button
							variant="filled"
							startIcon={<MdSave aria-hidden="true" />}
							pending={draft.saving}
							disabled={!draft.dirty || draft.invalid.size > 0}
							onClick={draft.save}
						>
							Save
						</Button>
						<Button intent="secondary" disabled={draft.saving} onClick={draft.cancel}>
							Cancel
						</Button>
						<span role="status">{draft.dirty ? "Unsaved changes" : "Editing"}</span>
					</>
				) : (
					!access.hidden(VERBS.edit) && (
						<Button
							startIcon={<MdEdit aria-hidden="true" />}
							disabled={!access.can(VERBS.edit)}
							title={access.can(VERBS.edit) ? undefined : access.reason(VERBS.edit)}
							onClick={() => {
								draft.edit();
								goTo("config");
							}}
						>
							Edit
						</Button>
					)
				)}
			</FloatingToolbar>
			<Tabs label="Server sections" value={current} onValueChange={(next) => goTo(next as ServerTab)} tabs={tabs} />
			<UpdateDialog server={server} game={gameData} players={players} open={updating} onOpenChange={setUpdating} />
			<DeleteServerDialog server={server} open={deleting} onOpenChange={setDeleting} onDelete={(deleteBackups) => remove.mutateAsync(deleteBackups)} />
			<OwnershipDialog server={server} open={transferring} onOpenChange={setTransferring} />
			<AlertDialog
				open={pendingTab !== null}
				onOpenChange={(open) => !open && setPendingTab(null)}
				title="Discard unsaved file changes?"
				description="The open file has changes that were not saved."
				cancelLabel="Keep editing"
				actionLabel="Discard"
				actionIntent="error"
				onAction={() => {
					const next = pendingTab;
					setPendingTab(null);
					setFilesDirty(false);
					if (next) {
						onTabChange(next);
					}
				}}
			/>
		</div>
	);
}
