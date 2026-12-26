import { beforeEach, describe, expect, it, vi } from "vitest";
import { allGames } from "./allGames";
import { api } from "./client";

const TOTAL = 669;

describe("allGames", () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it("reads every page once and keeps the order", async () => {
		const get = vi.spyOn(api, "GET").mockImplementation((async (_path: string, options: { params: { query: { page: number; per_page: number } } }) => {
			const { page, per_page } = options.params.query;
			const first = (page - 1) * per_page;
			const items = Array.from({ length: Math.min(per_page, TOTAL - first) }, (_, index) => ({ id: `g${first + index}` }));
			return { data: { items, page, per_page, total: TOTAL }, response: new Response() };
		}) as never);
		const games = await allGames();
		expect(games.map((game) => game.id)).toEqual(Array.from({ length: TOTAL }, (_, index) => `g${index}`));
		expect(get).toHaveBeenCalledTimes(4);
	});

	it("asks once when nothing is listed", async () => {
		const get = vi.spyOn(api, "GET").mockResolvedValue({ data: { items: [], page: 1, per_page: 200, total: 0 }, response: new Response() } as never);
		expect(await allGames()).toEqual([]);
		expect(get).toHaveBeenCalledTimes(1);
	});
});
