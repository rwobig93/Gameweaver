export type System = "linux" | "windows";

/** The operating systems a server can run on, in the order they are listed. */
export const SYSTEMS: readonly System[] = ["linux", "windows"];

export const SYSTEM_NAMES: Readonly<Record<System, string>> = { linux: "Linux", windows: "Windows" };

/** The two flags every game carries. */
export interface GameSystems {
	supports_linux: boolean;
	supports_windows: boolean;
}

export function systemsOf(game: GameSystems): System[] {
	return SYSTEMS.filter((system) => (system === "linux" ? game.supports_linux : game.supports_windows));
}

/**
 * A game's name for places that can only hold text. Entries of one game can share everything but their system, so the
 * systems follow the name unless the name already ends with them.
 */
export function gameLabel(game: GameSystems & { name: string }): string {
	const names = systemsOf(game).map((system) => SYSTEM_NAMES[system]);
	if (names.length === 1 && game.name.endsWith(`(${names[0]})`)) {
		return game.name;
	}
	return `${game.name} (${names.join(" and ") || "no system set"})`;
}
