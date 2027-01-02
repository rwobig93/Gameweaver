import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Badge, Button, Dialog, ErrorState, SegmentedControl, Skeleton, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { AddAllGames } from "./AddAllGames";
import type { Game } from "./api";
import { type CatalogEntry, catalogApi } from "./catalogApi";
import classes from "./Games.module.css";
import { UNTESTED_EXPLANATION, UntestedBadge } from "./Untested";

const SYSTEMS = [
	{ value: "any", label: "Any system" },
	{ value: "linux", label: "Linux" },
	{ value: "windows", label: "Windows" },
] as const;

type SystemFilter = (typeof SYSTEMS)[number]["value"];

function systemsText(entry: CatalogEntry): string {
	return [entry.supports_linux ? "Linux" : "", entry.supports_windows ? "Windows" : ""].filter(Boolean).join(", ") || "No system";
}

function CatalogList({ onAdded }: { onAdded: (game: Game) => void }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [term, setTerm] = useState("");
	const [system, setSystem] = useState<SystemFilter>("any");
	const query = useQuery({ queryKey: queryKeys.catalog.builtins(), queryFn: () => catalogApi.entries() });
	const add = useMutation({
		mutationFn: (entry: CatalogEntry) => catalogApi.add(entry.id),
		onSuccess: (game) => {
			void client.invalidateQueries({ queryKey: queryKeys.catalog.all() });
			toast({ title: `${game.name} added`, tone: "success" });
			onAdded(game);
		},
		onError: (error, entry) => toast({ title: `Could not add ${entry.name}`, description: describeError(error).message, tone: "error" }),
	});

	if (query.isPending) {
		return (
			<div role="status" aria-label="Loading the catalog">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError) {
		return <ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />;
	}

	const needle = term.trim().toLowerCase();
	const shown = query.data.filter(
		(entry) =>
			(!needle || entry.name.toLowerCase().includes(needle) || entry.slug.includes(needle)) &&
			(system === "any" || (system === "linux" ? entry.supports_linux : entry.supports_windows)),
	);

	return (
		<Stack>
			<TextField label="Search the catalog" type="search" value={term} autoComplete="off" onChange={(event) => setTerm(event.target.value)} />
			<SegmentedControl label="Operating system" options={SYSTEMS} value={system} onChange={setSystem} />
			<Stack direction="row" gap="sm">
				<Text role="status" tone="muted" size="sm">
					{shown.length} of {query.data.length} games shown
				</Text>
				<AddAllGames entries={query.data} />
			</Stack>
			{query.data.some((entry) => !entry.tested) ? (
				<Text tone="muted" size="sm">
					{UNTESTED_EXPLANATION}
				</Text>
			) : null}
			{shown.length === 0 ? <Text tone="muted">No game of the catalog matches.</Text> : null}
			<ul className={classes.entries} aria-label="Games of the catalog">
				{shown.map((entry) => (
					<li key={entry.id} className={classes.entry}>
						<div>
							<Stack direction="row" gap="sm">
								<strong>{entry.name}</strong>
								{entry.tested ? null : <UntestedBadge />}
								{entry.added ? <Badge tone="info">Already added</Badge> : null}
								{entry.removed ? <Badge tone="neutral">Removed here</Badge> : null}
							</Stack>
							<Text tone="muted" size="sm">
								{entry.source_kind === "steam" ? "Steam" : "Manual"} - {systemsText(entry)}
								{entry.java_min_major === null ? "" : ` - needs Java ${entry.java_min_major}`}
							</Text>
							{entry.eula_url ? (
								<Text size="sm">
									Needs a license to be accepted:{" "}
									<a href={entry.eula_url} target="_blank" rel="noopener noreferrer">
										License of {entry.name} (opens in a new tab)
									</a>
								</Text>
							) : null}
						</div>
						{entry.game_id ? (
							<Button asChild intent="neutral">
								<Link to="/games/$gameId" params={{ gameId: entry.game_id }} aria-label={`Open ${entry.name}`}>
									Open
								</Link>
							</Button>
						) : (
							<Button
								aria-label={`Add ${entry.name}`}
								pending={add.isPending && add.variables?.id === entry.id}
								onClick={() => add.mutate(entry)}
							>
								Add
							</Button>
						)}
					</li>
				))}
			</ul>
		</Stack>
	);
}

/** Adds a game of the catalog, which then follows its entry. */
export function AddFromCatalogDialog({ onAdded }: { onAdded: (game: Game) => void }) {
	const [open, setOpen] = useState(false);
	return (
		<Dialog
			open={open}
			onOpenChange={setOpen}
			size="lg"
			trigger={<Button intent="neutral">Add from catalog</Button>}
			title="Add a game from the catalog"
			description="The game follows its catalog entry: it gets updates, and its default profile is read only."
		>
			<CatalogList
				onAdded={(game) => {
					setOpen(false);
					onAdded(game);
				}}
			/>
		</Dialog>
	);
}
