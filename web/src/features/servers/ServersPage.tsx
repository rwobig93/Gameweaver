import { keepPreviousData, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { MdAdd, MdPlayArrow, MdStop } from "react-icons/md";
import { z } from "zod";
import { type DataColumn, DataTable, type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { PageHeader, PageLayout } from "@/components/layout";
import { GameName, gameLabel, StatusBadge } from "@/components/status";
import { Button, Card, Checkbox, GameArt, Text, useToast } from "@/components/ui";
import { dashboardApi } from "@/features/dashboard/api";
import { serverStatus } from "@/features/dashboard/format";
import { hostsApi } from "@/features/hosts/api";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { GuideEmptyState } from "@/features/shell/GuideEmptyState";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { type Server, serversApi } from "./api";
import { isRunning, isStopped } from "./connect";
import classes from "./Servers.module.css";

/** A value with a comma selects any of the named states. */
const STATES = [
	"running",
	"stopped",
	"starting",
	"stopping",
	"crashed",
	"failed",
	"crashed,failed",
	"installing",
	"updating",
	"installing,updating",
	"not_installed",
] as const;

export const serversSearchSchema = listSearchSchema({
	sorts: ["name", "state", "created_at", "updated_at"],
	defaultSort: "name",
	filters: { state: z.enum(STATES), game_id: z.string().max(64), host_id: z.string().max(64) },
});

const STATE_LABEL: Record<(typeof STATES)[number], string> = {
	running: "Running",
	stopped: "Stopped",
	starting: "Starting",
	stopping: "Stopping",
	crashed: "Crashed",
	failed: "Failed",
	"crashed,failed": "Crashed or failed",
	installing: "Installing",
	updating: "Updating",
	"installing,updating": "Installing or updating",
	not_installed: "Not installed",
};

function StatusCell({ server }: { server: Server }) {
	const [live, setLive] = useState<string | null>(null);
	useTopic(`server:${server.id}`, (payload) => {
		if (payload.type === "server_state") {
			setLive(payload.state);
		}
	});
	return <StatusBadge state={serverStatus(live ?? server.actual_state)} />;
}

/** Servers the caller can see, with search, state, game and host filters in the URL and bulk start and stop. */
export function ServersPage() {
	const client = useQueryClient();
	const { toast } = useToast();
	const controls = useListSearch(serversSearchSchema);
	const { search } = controls;
	const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
	const [working, setWorking] = useState(false);
	const breadcrumbs = useBreadcrumbs();

	const query = useQuery({
		queryKey: listQueryKey(queryKeys.servers.lists(), search),
		queryFn: () => serversApi.list(search),
		placeholderData: keepPreviousData,
	});
	const games = useQuery({ queryKey: queryKeys.dashboard.games(), queryFn: () => dashboardApi.games(), retry: false });
	const hosts = useQuery({ queryKey: queryKeys.dashboard.hosts(), queryFn: () => hostsApi.all(), retry: false });
	const gameById = new Map((games.data ?? []).map((game) => [game.id, game]));
	const hostName = new Map((hosts.data ?? []).map((host) => [host.id, host.name]));
	const rows = query.data?.items;
	const error = query.isError ? describeError(query.error) : null;
	const chosen = (rows ?? []).filter((row) => selected.has(row.id));

	const filters: FilterGroup[] = [
		{
			key: "state",
			label: "State",
			value: search.state,
			options: STATES.map((state) => ({ value: state, label: STATE_LABEL[state] })),
		},
		...(games.data && games.data.length > 0
			? [{ key: "game_id", label: "Game", value: search.game_id, options: games.data.map((game) => ({ value: game.id, label: gameLabel(game) })) }]
			: []),
		...(hosts.data && hosts.data.length > 1
			? [{ key: "host_id", label: "Host", value: search.host_id, options: hosts.data.map((host) => ({ value: host.id, label: host.name })) }]
			: []),
	];

	const toggle = (id: string): void => {
		setSelected((previous) => {
			const next = new Set(previous);
			if (!next.delete(id)) {
				next.add(id);
			}
			return next;
		});
	};

	const bulk = async (action: "start" | "stop"): Promise<void> => {
		const targets = chosen.filter((server) => (action === "start" ? isStopped(server) : isRunning(server)));
		if (targets.length === 0) {
			toast({ title: action === "start" ? "None of the selected servers is stopped" : "None of the selected servers is running", tone: "info" });
			return;
		}
		setWorking(true);
		const results = await Promise.allSettled(targets.map((server) => serversApi.act(server.id, action)));
		setWorking(false);
		const failed = results.filter((result) => result.status === "rejected").length;
		toast({
			title:
				failed === 0
					? `${action === "start" ? "Start" : "Stop"} requested for ${targets.length} servers`
					: `${failed} of ${targets.length} could not be ${action === "start" ? "started" : "stopped"}`,
			tone: failed === 0 ? "success" : "error",
		});
		setSelected(new Set());
		void client.invalidateQueries({ queryKey: queryKeys.servers.lists() });
	};

	const columns: DataColumn<Server>[] = [
		{
			id: "select",
			header: "Select",
			cell: (server) => (
				<Checkbox
					label={<span className="gw-sr-only">Select {server.name}</span>}
					checked={selected.has(server.id)}
					onCheckedChange={() => toggle(server.id)}
				/>
			),
		},
		{ id: "state", header: "State", sortField: "state", cell: (server) => <StatusCell server={server} /> },
		{
			id: "name",
			header: "Name",
			sortField: "name",
			primary: true,
			cell: (server) => (
				<Link to="/servers/$serverId" params={{ serverId: server.id }}>
					{server.name}
				</Link>
			),
		},
		{
			id: "game",
			header: "Game",
			cell: (server) => {
				const game = gameById.get(server.game_id);
				return game ? (
					<span className={classes.game}>
						<span className={classes.thumb}>
							<GameArt kind="cover" src={game.cover_image.url} lazy />
						</span>
						<GameName game={game} />
					</span>
				) : (
					"-"
				);
			},
		},
		{
			id: "host",
			header: "Host",
			cell: (server) => (
				<Link to="/hosts/$hostId" params={{ hostId: server.host_id }}>
					{hostName.get(server.host_id) ?? "Host"}
				</Link>
			),
		},
		{ id: "version", header: "Version", cell: (server) => server.build_version || "-" },
	];

	const empty = (
		<GuideEmptyState
			guide="docs/user/game-servers.md"
			title="No game servers"
			description="Create a server to run a game on one of your hosts."
			action={
				<Button asChild startIcon={<MdAdd aria-hidden="true" />}>
					<Link to="/servers/new">Create a server</Link>
				</Button>
			}
		/>
	);

	return (
		<PageLayout>
			<PageHeader
				title="Servers"
				breadcrumbs={breadcrumbs}
				actions={
					<Button asChild variant="filled" startIcon={<MdAdd aria-hidden="true" />}>
						<Link to="/servers/new">New server</Link>
					</Button>
				}
			/>
			<ListToolbar
				searchLabel="Search servers"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filters}
				onFilterChange={controls.setFilter}
			/>
			<Card className={classes.bulk}>
				<Text as="span" tone="muted" role="status">
					{chosen.length === 0 ? "Select servers to start or stop several at once" : `${chosen.length} selected`}
				</Text>
				{chosen.length > 0 ? (
					<>
						<Button
							intent="success"
							startIcon={<MdPlayArrow aria-hidden="true" />}
							pending={working}
							disabled={!chosen.some((server) => isStopped(server))}
							onClick={() => void bulk("start")}
						>
							Start selected
						</Button>
						<Button
							intent="neutral"
							startIcon={<MdStop aria-hidden="true" />}
							pending={working}
							disabled={!chosen.some((server) => isRunning(server))}
							onClick={() => void bulk("stop")}
						>
							Stop selected
						</Button>
						<Button intent="neutral" onClick={() => setSelected(new Set())}>
							Clear selection
						</Button>
					</>
				) : null}
			</Card>
			<DataTable
				label="Servers"
				columns={columns}
				rows={rows}
				rowKey={(server) => server.id}
				loading={query.isPending}
				fetching={query.isFetching}
				error={error}
				onRetry={() => void query.refetch()}
				sort={{ field: search.sort, dir: search.dir }}
				onSort={controls.toggleSort}
				filtered={controls.filtered}
				onClearFilters={controls.clearFilters}
				empty={empty}
				viewKey={JSON.stringify(search)}
				isActive={isRunning}
			/>
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
		</PageLayout>
	);
}
