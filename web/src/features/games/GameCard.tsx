import { Link } from "@tanstack/react-router";
import { useId, useState } from "react";
import { SystemList } from "@/components/status";
import { Card, GameArt } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import type { Game } from "./api";
import classes from "./Games.module.css";

export interface GameCardProps {
	game: Game;
	/** Shows the name under the poster; the link keeps its accessible name either way. */
	showName: boolean;
}

/** A poster card linking to the game, with the systems it runs on; a game without art of its own always shows its name. */
export function GameCard({ game, showName }: GameCardProps) {
	const { url } = game.cover_image;
	const [failed, setFailed] = useState<string | null>(null);
	const hasArt = url !== null && url !== failed;
	const named = showName || !hasArt;
	const systemsId = useId();
	return (
		<Card interactive className={cx(classes.card, "border-rainbow")}>
			<Link to="/games/$gameId" params={{ gameId: game.id }} className={classes.link} aria-label={game.name} aria-describedby={systemsId}>
				<GameArt kind="cover" src={url} lazy onFallback={() => setFailed(url)} />
				<span className={named ? classes.name : classes.foot}>
					{named ? <span>{game.name}</span> : null}
					<SystemList id={systemsId} game={game} compact />
				</span>
			</Link>
		</Card>
	);
}
