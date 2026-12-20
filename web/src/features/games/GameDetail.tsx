import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { SafeRichText } from "@/components/safe";
import { Badge, Button, ConfirmDestructive, ErrorState, SectionHeader, Skeleton, useToast } from "@/components/ui";
import { GameCostField } from "@/features/currency";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { downloadJson } from "@/lib/download";
import { gamesApi } from "./api";
import { EditGameDialog } from "./EditGameDialog";
import classes from "./Games.module.css";
import { OsBadges } from "./GamesPage";
import { VersionCheckForm } from "./VersionCheckForm";
import { VersionFilesDialog } from "./VersionFilesDialog";
import { VersionTable } from "./VersionTable";

export interface GameDetailProps {
	gameId: string;
	/** Called after the game was deleted. */
	onDeleted?: () => void;
}

/** A game with its Steam or store information, versions and, for manual games, files and version check. */
export function GameDetail({ gameId, onDeleted }: GameDetailProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const game = useQuery({ queryKey: queryKeys.catalogue.game(gameId), queryFn: () => gamesApi.get(gameId) });
	const versions = useQuery({ queryKey: queryKeys.catalogue.versions(gameId), queryFn: () => gamesApi.versions(gameId), enabled: game.isSuccess });

	const refresh = () => {
		void client.invalidateQueries({ queryKey: queryKeys.catalogue.game(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalogue.versions(gameId) });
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
	const sync = useMutation({
		mutationFn: () => gamesApi.syncSteam(),
		onSuccess: () => toast({ title: "Steam sync started", description: "The games list updates when it finishes.", tone: "info" }),
		onError: failed("Could not start the Steam sync"),
	});
	const remove = useMutation({
		mutationFn: () => gamesApi.remove(gameId),
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.games() });
			onDeleted?.();
		},
		onError: (error) => {
			failed("Could not delete the game")(error);
			throw error;
		},
	});

	if (game.isPending) {
		return (
			<div role="status" aria-label="Loading game">
				<Skeleton shape="block" />
				<Skeleton shape="block" />
			</div>
		);
	}
	if (game.isError) {
		const described = describeError(game.error);
		return (
			<ErrorState message={described.message} {...(described.requestId ? { requestId: described.requestId } : {})} onRetry={() => void game.refetch()} />
		);
	}

	const data = game.data;
	const steam = data.source_kind === "steam";
	const image = data.header_image_url || data.cover_image_url;
	const facts: [string, string][] = [
		["Latest version", data.latest_version || "unknown"],
		["Developers", data.developers.join(", ")],
		["Publishers", data.publishers.join(", ")],
		["Genres", data.genres.join(", ")],
		["Steam app id", data.steam_app_id === null ? "" : String(data.steam_app_id)],
		["Dedicated server app id", data.steam_server_app_id === null ? "" : String(data.steam_server_app_id)],
	];

	return (
		<>
			<div className={classes.header}>
				{image ? <img className={classes.cover} src={image} alt="" referrerPolicy="no-referrer" /> : null}
				<div className={classes.facts}>
					<h1>{data.name}</h1>
					<div className={classes.badges}>
						<Badge tone={steam ? "info" : "neutral"}>{steam ? "Steam" : "Manual"}</Badge>
						<OsBadges game={data} />
					</div>
					{data.store_url ? (
						<a href={data.store_url} target="_blank" rel="noopener noreferrer">
							Store page (opens in a new tab)
						</a>
					) : null}
					<dl className={classes.report}>
						{facts
							.filter(([, value]) => value !== "")
							.map(([term, value]) => (
								<div key={term}>
									<dt>{term}</dt>
									<dd>{value}</dd>
								</div>
							))}
					</dl>
					<GameCostField gameId={gameId} />
					<div className={classes.controls}>
						<Link to="/profiles" search={{ game_id: data.id }}>
							Profiles of this game
						</Link>
						<EditGameDialog game={data} trigger={<Button>Edit game</Button>} />
						<Button
							onClick={async () => {
								const exported = await gamesApi.exportGame(gameId);
								downloadJson(exported.filename, exported.document);
							}}
						>
							Export game
						</Button>
						<ConfirmDestructive
							targetName={data.name}
							verb="Delete"
							requireTyping
							consequences="The game, its versions, files and profiles are removed. Games with servers cannot be deleted."
							onConfirm={() => remove.mutateAsync()}
							trigger={<Button intent="error">Delete game</Button>}
						/>
					</div>
				</div>
			</div>

			{data.description ? (
				<section className={classes.section} aria-label="Description">
					{steam ? <SafeRichText source={data.description} profile="store-description" format="html" /> : <p>{data.description}</p>}
				</section>
			) : null}

			<section className={classes.section} aria-label="Versions">
				<SectionHeader
					title="Versions"
					actions={
						steam ? (
							<>
								<Button pending={checkNow.isPending} onClick={() => checkNow.mutate()}>
									Check now
								</Button>
								<Button pending={sync.isPending} onClick={() => sync.mutate()}>
									Sync Steam catalogue
								</Button>
							</>
						) : (
							<VersionFilesDialog gameId={gameId} trigger={<Button>Manage version files</Button>} />
						)
					}
				/>
				{versions.isPending ? (
					<div role="status" aria-label="Loading versions">
						<Skeleton shape="block" />
					</div>
				) : versions.isError ? (
					<ErrorState message={describeError(versions.error).message} onRetry={() => void versions.refetch()} />
				) : (
					<VersionTable versions={versions.data} />
				)}
			</section>

			{steam ? null : (
				<section className={classes.section} aria-label="Version check">
					<SectionHeader title="Version check" />
					<VersionCheckForm gameId={gameId} />
				</section>
			)}
		</>
	);
}
