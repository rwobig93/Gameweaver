import type { Game } from "./api";
import { GameCard } from "./GameCard";
import classes from "./Games.module.css";

export interface GameGridProps {
	games: Game[];
	showNames: boolean;
}

/** Poster grid of the games on the current page. */
export function GameGrid({ games, showNames }: GameGridProps) {
	return (
		<ul className={classes.grid} aria-label="Games">
			{games.map((game) => (
				<li key={game.id}>
					<GameCard game={game} showName={showNames} />
				</li>
			))}
		</ul>
	);
}
