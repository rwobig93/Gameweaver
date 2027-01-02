import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type KeyValueItem, KeyValueList } from "@/components/data";
import { PageHeader, PageLayout, Section, Stack } from "@/components/layout";
import { SafeRichText } from "@/components/safe";
import { SystemList, systemsOf } from "@/components/status";
import { Alert, Badge, Button, Card, ConfirmDestructive, ErrorState, GameArt, Skeleton, Text, useToast } from "@/components/ui";
import { GameCostField } from "@/features/currency";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { downloadJson } from "@/lib/download";
import { type Game, gamesApi, type TextOrigin, type TextOrigins } from "./api";
import { CatalogLinkSection } from "./CatalogLinkSection";
import { CatalogUpdatesNotice } from "./CatalogUpdatesNotice";
import { EditGameDialog } from "./EditGameDialog";
import { SteamSyncActions } from "./SteamSyncActions";
import { VersionCheckForm } from "./VersionCheckForm";
import { VersionFilesDialog } from "./VersionFilesDialog";
import { VersionTable } from "./VersionTable";

const ORIGINS: readonly [TextOrigin, string][] = [
	["steam", "Steam"],
	["catalog", "Game catalog"],
	["edited", "Edited here"],
];

/** The texts by where they come from, such as "Steam (description, genres), Game catalog (publishers)". */
function textSources(origins: TextOrigins): string {
	return ORIGINS.map(([origin, label]) => {
		const fields = Object.entries(origins).filter(([, from]) => from === origin);
		return fields.length > 0 ? `${label} (${fields.map(([field]) => field).join(", ")})` : "";
	})
		.filter((part) => part !== "")
		.join(", ");
}

export interface GameDetailProps {
	gameId: string;
	/** Called after the game was deleted. */
	onDeleted?: () => void;
}

/** A game with its Steam or store information, versions and, for manual games, files and version check. */
export function GameDetail({ gameId, onDeleted }: GameDetailProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const game = useQuery({ queryKey: queryKeys.catalog.game(gameId), queryFn: () => gamesApi.get(gameId) });
	const versions = useQuery({ queryKey: queryKeys.catalog.versions(gameId), queryFn: () => gamesApi.versions(gameId), enabled: game.isSuccess });

	const refresh = () => {
		void client.invalidateQueries({ queryKey: queryKeys.catalog.game(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalog.versions(gameId) });
	};
	const failed = (title: string) => (error: unknown) => {
		const described = describeError(error);
		toast({ title, description: described.message, tone: "error", ...(described.requestId ? { copyText: described.requestId } : {}) });
	};
	const checkNow = useMutation({
		mutationFn: () => gamesApi.checkSteam(gameId),
		onSuccess: () => {
			refresh();
			toast({ title: "Version check finished", tone: "success" });
		},
		onError: failed("Could not check for a new version"),
	});
	const remove = useMutation({
		mutationFn: () => gamesApi.remove(gameId),
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.catalog.games() });
			onDeleted?.();
		},
		onError: (error) => {
			failed("Could not delete the game")(error);
			throw error;
		},
	});

	if (game.isPending) {
		return (
			<PageLayout>
				<Card role="status" aria-label="Loading game">
					<Stack>
						<Skeleton shape="block" />
						<Skeleton shape="block" />
					</Stack>
				</Card>
			</PageLayout>
		);
	}
	if (game.isError) {
		const described = describeError(game.error);
		return (
			<PageLayout>
				<ErrorState
					message={described.message}
					{...(described.requestId ? { requestId: described.requestId } : {})}
					onRetry={() => void game.refetch()}
				/>
			</PageLayout>
		);
	}

	const data = game.data;
	const steam = data.source_kind === "steam";
	const origin = data.text_origins?.description;
	// A text that somebody wrote or an earlier release stored may have the markup of the store
	const markup = steam && origin !== "steam" && origin !== "catalog";
	const facts: KeyValueItem[] = [
		{ label: "Latest version", value: data.latest_version || "unknown" },
		{ label: "Developers", value: data.developers.join(", ") },
		{ label: "Publishers", value: data.publishers.join(", ") },
		{ label: "Genres", value: data.genres.join(", ") },
		{ label: "Source of the texts", value: data.text_origins ? textSources(data.text_origins) : "" },
		{ label: "Steam app id", value: data.steam_app_id === null ? "" : String(data.steam_app_id) },
		{ label: "Dedicated server app id", value: data.steam_server_app_id === null ? "" : String(data.steam_server_app_id) },
		{
			label: "Store page",
			value: data.store_url ? (
				<a href={data.store_url} target="_blank" rel="noopener noreferrer">
					Store page (opens in a new tab)
				</a>
			) : (
				""
			),
		},
	];

	return (
		<PageLayout>
			<GameHeader
				game={data}
				onExport={async () => {
					const exported = await gamesApi.exportGame(gameId);
					downloadJson(exported.filename, exported.document);
				}}
			/>

			<CatalogUpdatesNotice gameId={gameId} />

			{systemsOf(data).length === 0 ? (
				<Alert tone="warning" title="No system set">
					No server can be created from this game. Choose Edit game and select the systems it runs on
				</Alert>
			) : null}

			<Section title="Details">
				<KeyValueList items={facts.filter((item) => item.value !== "")} />
				<GameCostField gameId={gameId} />
			</Section>

			<CatalogLinkSection game={data} />

			{data.description ? (
				<Section title="Description">
					{markup ? <SafeRichText source={data.description} profile="store-description" format="html" /> : <Text>{data.description}</Text>}
				</Section>
			) : null}

			<Section
				title="Versions"
				flush={versions.isSuccess}
				actions={
					steam ? (
						<>
							<Button intent="neutral" pending={checkNow.isPending} onClick={() => checkNow.mutate()}>
								Check now
							</Button>
							<SteamSyncActions />
						</>
					) : (
						<VersionFilesDialog gameId={gameId} trigger={<Button intent="neutral">Manage version files</Button>} />
					)
				}
			>
				{versions.isPending ? (
					<div role="status" aria-label="Loading versions">
						<Skeleton shape="block" />
					</div>
				) : versions.isError ? (
					<ErrorState message={describeError(versions.error).message} onRetry={() => void versions.refetch()} />
				) : (
					<VersionTable versions={versions.data} />
				)}
			</Section>

			{steam ? null : (
				<Section title="Version check">
					<VersionCheckForm gameId={gameId} />
				</Section>
			)}

			<Section title="Danger zone" tone="error">
				<Text tone="muted">Deleting removes the game, its versions, files and profiles.</Text>
				<Stack direction="row" gap="sm">
					<ConfirmDestructive
						targetName={data.name}
						verb="Delete"
						requireTyping
						consequences="The game, its versions, files and profiles are removed. Games with servers cannot be deleted."
						onConfirm={() => remove.mutateAsync()}
						trigger={<Button intent="error">Delete game</Button>}
					/>
				</Stack>
			</Section>
		</PageLayout>
	);
}

function GameHeader({ game, onExport }: { game: Game; onExport: () => Promise<void> }) {
	const breadcrumbs = useBreadcrumbs();
	const steam = game.source_kind === "steam";
	return (
		<PageHeader
			title={game.name}
			breadcrumbs={breadcrumbs}
			media={<GameArt kind="header" src={game.header_image.url} />}
			meta={
				<>
					<Badge tone={steam ? "info" : "neutral"}>{steam ? "Steam" : "Manual"}</Badge>
					<SystemList game={game} />
				</>
			}
			actions={
				<>
					<Button asChild intent="neutral">
						<Link to="/profiles" search={{ game_id: game.id }}>
							Profiles of this game
						</Link>
					</Button>
					<Button intent="neutral" onClick={() => void onExport()}>
						Export game
					</Button>
					<EditGameDialog
						game={game}
						trigger={
							<Button intent="primary" variant="filled">
								Edit game
							</Button>
						}
					/>
				</>
			}
		/>
	);
}
