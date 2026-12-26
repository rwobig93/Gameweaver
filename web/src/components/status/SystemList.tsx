import { FaLinux, FaWindows } from "react-icons/fa6";
import { Badge } from "@/components/ui";
import classes from "./SystemList.module.css";
import { type GameSystems, SYSTEM_NAMES, type System, systemsOf } from "./systems";

const ICONS = { linux: FaLinux, windows: FaWindows } as const;

/** One operating system as a badge with its icon and name. */
export function SystemBadge({ system }: { system: System }) {
	const Icon = ICONS[system];
	return <Badge icon={<Icon />}>{SYSTEM_NAMES[system]}</Badge>;
}

export interface SystemListProps {
	game: GameSystems;
	/** Icons only, for tiles and table cells; each system is still named as hidden text. */
	compact?: boolean;
	/** Lets the element around it point here as its description. */
	id?: string;
}

/** The operating systems a game's servers run on; a game without any says so. */
export function SystemList({ game, compact = false, id }: SystemListProps) {
	const systems = systemsOf(game);
	return (
		<span id={id} className={classes.list}>
			{systems.length === 0 ? <Badge tone="warning">No system set</Badge> : null}
			{systems.map((system) => {
				if (!compact) {
					return <SystemBadge key={system} system={system} />;
				}
				const Icon = ICONS[system];
				return (
					<span key={system} title={SYSTEM_NAMES[system]} className={classes.icon}>
						<Icon aria-hidden="true" />
						<span className="gw-sr-only">{SYSTEM_NAMES[system]}</span>
					</span>
				);
			})}
		</span>
	);
}

/** A game's name followed by its systems, wherever a game is named beside other content. */
export function GameName({ game }: { game: GameSystems & { name: string } }) {
	return (
		<span className={classes.named}>
			<span>{game.name}</span>
			<SystemList game={game} compact />
		</span>
	);
}
