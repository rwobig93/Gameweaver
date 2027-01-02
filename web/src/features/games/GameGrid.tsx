import type { Game } from "./api";
import { GameCard } from "./GameCard";
import classes from "./Games.module.css";
import { isUntested } from "./Untested";

export interface GameGridProps {
	games: Game[];
	showNames: boolean;
	/** Ids of the catalog entries nobody ran. */
	untested: ReadonlySet<string>;
}

/** Poster grid of the games on the current page. */
export function GameGrid({ games, showNames, untested }: GameGridProps) {
	return (
		<ul className={classes.grid} aria-label="Games">
			{games.map((game) => (
				<li key={game.id}>
					<GameCard game={game} showName={showNames} untested={isUntested(game, untested)} />
				</li>
			))}
		</ul>
	);
}
