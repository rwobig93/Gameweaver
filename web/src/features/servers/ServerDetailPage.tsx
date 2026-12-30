import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdSave } from "react-icons/md";
import { z } from "zod";
import { FloatingToolbar, PageLayout, Stack } from "@/components/layout";
import { Alert, AlertDialog, Button, ErrorState, Skeleton, Tabs, Text, useToast } from "@/components/ui";
import { ConsoleView, LogViewer } from "@/features/console";
import { hostsApi } from "@/features/hosts/api";
import { MetricsPanel } from "@/features/metrics";
import { SchedulesPanel } from "@/features/schedules";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { type Server, serversApi } from "./api";
import { DeleteServerDialog } from "./DeleteServerDialog";
import { EditGuard } from "./EditGuard";
import { LicenseQuestion } from "./LicenseQuestion";
import { consoleSteps } from "./launchSteps";
import { MissingProgramOffer } from "./MissingProgramOffer";
import { useFailureToast } from "./notify";
import { OwnershipDialog } from "./OwnershipDialog";
import { useServerAccess, VERBS, type Viewer } from "./permissions";
import { ServerHeader } from "./ServerHeader";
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

const MISSING_LABEL: Partial<Record<string, string>> = {
	password: "a join password",
	admin_password: "an admin password",
	rcon_password: "an RCON password",
	game_token: "a game token",
	max_players: "a player limit",
	memory_min_mb: "a minimum memory",
	memory_max_mb: "a maximum memory",
};

/** What the server lacks, in the words of the game where it has some. */
function missingOf(server: Server): string[] {
	const own = (name: string) => server.value_help.find((value) => value.name === name)?.label;
	return [...server.missing_values.map((name) => own(name) ?? MISSING_LABEL[name] ?? name), ...server.missing_variables.map((variable) => variable.label)];
}

export interface ServerDetailPageProps {
	serverId: string;
	tab: ServerTab;
	onTabChange: (tab: ServerTab) => void;
	viewer: Viewer;
	/** Called once the server is gone: after a delete, or when another session removed it. */
	onGone: () => void;
}

/** One server: live status and controls, an edit bar in edit mode and URL-backed tabs. */
export function ServerDetailPage({ serverId, tab, onTabChange, viewer, onGone }: ServerDetailPageProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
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
		onError: (error) => fail("Could not change the favorite", error),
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
			<PageLayout>
				<div role="status" aria-label="Loading server">
					<Skeleton shape="block" />
					<Skeleton shape="block" />
				</div>
			</PageLayout>
		);
	}
	if (query.isError || !server) {
		const error = describeError(query.error);
		const missing = query.error instanceof ApiError && query.error.status === 404;
		return (
			<PageLayout>
				<ErrorState
					message={missing ? "This server does not exist or you cannot see it." : error.message}
					{...(error.requestId ? { requestId: error.requestId } : {})}
					onRetry={() => void query.refetch()}
					retryPending={query.isFetching}
				/>
			</PageLayout>
		);
	}

	const gameData = game.data;
	const hostData = host.data;
	const isOwnerOrAdmin = viewer.admin || server.owner_id === viewer.userId;
	const updateAvailable =
		server.actual_state !== "not_installed" &&
		Boolean(server.available_version) &&
		Boolean(server.build_version) &&
		server.available_version !== server.build_version;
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

	const tabs = [
		{
			value: "overview",
			label: "Overview",
			content: <OverviewTab server={server} game={gameData} access={access} onUpdate={() => setUpdating(true)} />,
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

	const missing = missingOf(server);

	return (
		<PageLayout>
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
				editing={draft.editing}
				onEdit={() => {
					draft.edit();
					goTo("config");
				}}
				onFavorite={(next) => favorite.mutate(next)}
				onTransfer={isOwnerOrAdmin ? () => setTransferring(true) : undefined}
				onDelete={() => setDeleting(true)}
			/>
			{hostOffline ? (
				<Alert tone="warning">The host is {hostData.status}. Commands wait until it reconnects, and the state shown may be out of date.</Alert>
			) : null}
			{server.license && server.eula_accepted_at === null ? (
				<LicenseQuestion server={server} url={server.license.url} game={gameData?.name ?? "this game"} canAccept={access.can(VERBS.edit)} />
			) : null}
			{missing.length > 0 ? (
				<Alert tone="warning" role="note">
					<Stack gap="sm">
						<span>The game does not start without {missing.join(" and ")}. A running server keeps running until it is stopped.</span>
						{tab !== "config" ? (
							<div>
								<Button intent="neutral" onClick={() => goTo("config")}>
									Open the configuration
								</Button>
							</div>
						) : null}
					</Stack>
				</Alert>
			) : null}
			{config.data?.update_needed ? (
				<Alert tone="warning" role="note">
					The profile changed how this server starts. It keeps running with its previous settings until you stop and update it.
				</Alert>
			) : null}
			{config.data?.applies_at_start ? (
				<Alert tone="info" role="note">
					The profile changed how this server starts. The change applies at its next start.
				</Alert>
			) : null}
			<MissingProgramOffer
				serverId={serverId}
				gameId={server.game_id}
				linked={gameData?.managed_by === "catalog" || gameData?.managed_by === "upstream"}
				canEditServer={access.can(VERBS.edit)}
				disabled={draft.editing}
			/>
			{draft.editing ? (
				<FloatingToolbar label="Server actions">
					<Button
						variant="filled"
						startIcon={<MdSave aria-hidden="true" />}
						pending={draft.saving}
						disabled={!draft.dirty || draft.invalid.size > 0}
						onClick={draft.save}
					>
						Save
					</Button>
					<Button intent="neutral" disabled={draft.saving} onClick={draft.cancel}>
						Cancel
					</Button>
					<Text as="span" tone="muted" role="status">
						{draft.dirty ? "Unsaved changes" : "Editing"}
					</Text>
				</FloatingToolbar>
			) : null}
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
		</PageLayout>
	);
}
