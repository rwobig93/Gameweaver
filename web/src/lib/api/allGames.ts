import { api, unwrap } from "./client";
import type { components } from "./gen/schema";

type GameView = components["schemas"]["GameView"];

/** The most entries the server puts on one page. */
const PAGE_SIZE = 200;

/** Every game by name. The list has several pages, and a name or a choice from a later one must not go missing. */
export async function allGames(): Promise<GameView[]> {
	const read = async (page: number) => unwrap(await api.GET("/api/v1/games", { params: { query: { sort: "name", dir: "asc", page, per_page: PAGE_SIZE } } }));
	const first = await read(1);
	const pages = Math.ceil(first.total / PAGE_SIZE);
	const rest = await Promise.all(Array.from({ length: Math.max(0, pages - 1) }, (_, index) => read(index + 2)));
	return [first, ...rest].flatMap((page) => page.items);
}
