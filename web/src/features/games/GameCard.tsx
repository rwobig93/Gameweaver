import { Link } from "@tanstack/react-router";
import { MdSportsEsports } from "react-icons/md";
import { Card } from "@/components/ui";
import type { Game } from "./api";
import classes from "./Games.module.css";

export interface GameCardProps {
	game: Game;
	/** Shows the name over the poster; the link keeps its accessible name either way. */
	showName: boolean;
}

/** A poster card linking to the game; a game without art shows its name on a plain tile. */
export function GameCard({ game, showName }: GameCardProps) {
	const image = game.cover_image_url || game.header_image_url;
	return (
		<Card interactive className={classes.card}>
			<Link to="/games/$gameId" params={{ gameId: game.id }} className={classes.link} aria-label={game.name}>
				{image ? (
					<>
						<img className={classes.poster} src={image} alt="" loading="lazy" referrerPolicy="no-referrer" />
						{showName ? <span className={classes.name}>{game.name}</span> : null}
					</>
				) : (
					<span className={classes.placeholder}>
						<span className={classes.glyph} aria-hidden="true">
							<MdSportsEsports />
						</span>
						<span className={classes.title}>{game.name}</span>
					</span>
				)}
			</Link>
		</Card>
	);
}
