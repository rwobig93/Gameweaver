import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { z } from "zod";
import { type DataColumn, DataTable, type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { PageHeader, PageLayout, Stack } from "@/components/layout";
import { GameName, gameLabel } from "@/components/status";
import { Badge, Button, Dialog, DialogClose, EmptyState, Select, TextField, useToast } from "@/components/ui";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { allGames } from "@/lib/api/allGames";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type ProfileSummary, profilesApi } from "./api";
import { ImportExportDialog } from "./ImportExportDialog";

export const profilesSearchSchema = listSearchSchema({
	sorts: ["name", "created_at", "updated_at", "kind"],
	defaultSort: "name",
	filters: { kind: z.enum(["default", "shared"]), game_id: z.string().max(64), in_use: z.enum(["true", "false"]) },
});

const KIND_FILTERS = [
	{ value: "default", label: "Default" },
	{ value: "shared", label: "Shared" },
];

const USE_FILTERS = [
	{ value: "true", label: "In use" },
	{ value: "false", label: "Not in use" },
];

function CreateProfileDialog({ onCreated }: { onCreated: (id: string) => void }) {
	const [open, setOpen] = useState(false);
	const [name, setName] = useState("");
	const [gameId, setGameId] = useState<string | null>(null);
	const { toast } = useToast();
	const games = useQuery({
		queryKey: [...queryKeys.catalog.games(), "lookup"],
		queryFn: allGames,
		enabled: open,
	});
	const create = useMutation({
		mutationFn: () => profilesApi.createShared(gameId ?? "", name.trim()),
		onSuccess: (profile) => {
			setOpen(false);
			setName("");
			setGameId(null);
			onCreated(profile.id);
		},
		onError: (error) => toast({ title: "Could not create the profile", description: describeError(error).message, tone: "error" }),
	});
	const nameError = name.trim() === "" ? "Enter a name" : undefined;

	return (
		<Dialog
			open={open}
			onOpenChange={setOpen}
			trigger={<Button variant="filled">Create profile</Button>}
			title="Create a shared profile"
			description="A shared profile changes settings of a game's default profile and can be used by several servers."
		>
			<form
				onSubmit={(event) => {
					event.preventDefault();
					if (!nameError && gameId) {
						create.mutate();
					}
				}}
			>
				<Stack>
					<TextField
						label="Name"
						value={name}
						maxLength={128}
						error={name === "" ? undefined : nameError}
						onChange={(event) => setName(event.target.value)}
					/>
					<Select
						label="Game"
						showLabel
						placeholder={games.isPending ? "Loading games" : "Choose a game"}
						{...(gameId ? { value: gameId } : {})}
						options={(games.data ?? []).map((game) => ({ value: game.id, label: gameLabel(game) }))}
						onValueChange={setGameId}
					/>
					<Stack direction="row" gap="sm">
						<Button type="submit" variant="filled" pending={create.isPending} disabled={Boolean(nameError) || !gameId}>
							Create
						</Button>
						<DialogClose asChild>
							<Button intent="neutral">Cancel</Button>
						</DialogClose>
					</Stack>
				</Stack>
			</form>
		</Dialog>
	);
}

/** The profiles list: search, kind filter, sorting and paging in the URL, plus create and import. */
export function ProfileList() {
	const breadcrumbs = useBreadcrumbs();
	const controls = useListSearch(profilesSearchSchema);
	const { search } = controls;
	const navigate = useNavigate();
	const client = useQueryClient();

	const query = useQuery({
		queryKey: listQueryKey(queryKeys.catalog.profiles(), search),
		queryFn: () => profilesApi.list(search),
		placeholderData: keepPreviousData,
	});
	const games = useQuery({
		queryKey: [...queryKeys.catalog.games(), "lookup"],
		queryFn: allGames,
	});
	const gameById = new Map((games.data ?? []).map((game) => [game.id, game]));

	const columns: DataColumn<ProfileSummary>[] = [
		{
			id: "name",
			header: "Name",
			sortField: "name",
			primary: true,
			cell: (row) => (
				<Link to="/profiles/$profileId" params={{ profileId: row.id }}>
					{row.name}
				</Link>
			),
		},
		{
			id: "game",
			header: "Game",
			cell: (row) => {
				const game = gameById.get(row.game_id);
				return game ? <GameName game={game} /> : "";
			},
		},
		{
			id: "kind",
			header: "Kind",
			sortField: "kind",
			cell: (row) => (
				<Stack direction="row" gap="sm">
					<Badge tone={row.kind === "default" ? "primary" : "info"}>{row.kind}</Badge>
					{row.review_required ? <Badge tone="warning">needs review</Badge> : null}
				</Stack>
			),
		},
		{ id: "servers", header: "Servers", cell: (row) => row.server_count },
		{ id: "updated", header: "Updated", sortField: "updated_at", cell: (row) => formatDateTime(row.updated_at) },
	];

	const filters: FilterGroup[] = [
		{ key: "kind", label: "Kind", value: typeof search.kind === "string" ? search.kind : undefined, options: KIND_FILTERS },
		{ key: "in_use", label: "Use", value: typeof search.in_use === "string" ? search.in_use : undefined, options: USE_FILTERS },
	];
	const error = query.isError ? describeError(query.error) : null;

	return (
		<PageLayout>
			<PageHeader
				title="Profiles"
				breadcrumbs={breadcrumbs}
				actions={
					<>
						<ImportExportDialog
							subject="profile"
							trigger={<Button intent="neutral">Import</Button>}
							onImported={() => void client.invalidateQueries({ queryKey: queryKeys.catalog.profiles() })}
						/>
						<CreateProfileDialog onCreated={(profileId) => void navigate({ to: "/profiles/$profileId", params: { profileId } })} />
					</>
				}
			/>
			<ListToolbar
				searchLabel="Search profiles"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filters}
				onFilterChange={controls.setFilter}
			/>
			<DataTable
				label="Profiles"
				columns={columns}
				rows={query.data?.items}
				rowKey={(row) => row.id}
				loading={query.isPending}
				fetching={query.isFetching}
				error={error}
				onRetry={() => void query.refetch()}
				sort={{ field: search.sort, dir: search.dir }}
				onSort={controls.toggleSort}
				filtered={controls.filtered}
				onClearFilters={controls.clearFilters}
				empty={<EmptyState title="No profiles" description="Create a shared profile or import one to get started." />}
				viewKey={JSON.stringify(search)}
				isActive={(row) => row.server_count > 0}
			/>
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
		</PageLayout>
	);
}
