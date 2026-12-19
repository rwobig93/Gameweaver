import { createMemoryHistory, createRootRoute, createRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, render, screen } from "@testing-library/react";
import { useEffect } from "react";
import { z } from "zod";
import { listSearchSchema } from "./listSearchSchema";
import { listQueryKey, SEARCH_DEBOUNCE_MS, toListQuery, useListSearch } from "./useListSearch";

const schema = listSearchSchema({ sorts: ["name", "created"], filters: { game: z.enum(["valheim", "conan"]) } });
type Controls = ReturnType<typeof useListSearch<z.infer<typeof schema>>>;

const holder: { controls?: Controls } = {};

function Page() {
	const controls = useListSearch(schema);
	useEffect(() => {
		holder.controls = controls;
	});
	return <output aria-label="state">{JSON.stringify(controls.search)}</output>;
}

async function setup(url: string) {
	const root = createRootRoute();
	const route = createRoute({ getParentRoute: () => root, path: "/items", component: Page });
	const history = createMemoryHistory({ initialEntries: [url] });
	const router = createRouter({ routeTree: root.addChildren([route]), history });
	await act(async () => {
		render(<RouterProvider router={router} />);
	});
	await screen.findByLabelText("state");
	return {
		router,
		get: () => holder.controls as Controls,
		state: () => JSON.parse(screen.getByLabelText("state").textContent ?? "{}") as Record<string, unknown>,
		location: () => router.state.location.search as Record<string, unknown>,
	};
}

describe("useListSearch", () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	it("coerces an invalid page to 1", async () => {
		const page = await setup("/items?page=abc&sort=bogus");
		expect(page.state()).toMatchObject({ page: 1, sort: "name" });
	});

	it("round-trips state to the URL and back", async () => {
		const page = await setup("/items");
		await act(async () => {
			page.get().setFilter("game", "valheim");
		});
		await act(async () => {
			page.get().toggleSort("created");
		});
		await act(async () => {
			page.get().setPage(3);
		});
		expect(page.location()).toEqual({ game: "valheim", sort: "created", page: 3 });
		const before = page.state();
		expect(before).toMatchObject({ game: "valheim", sort: "created", dir: "asc", page: 3 });
		cleanup();

		const reloaded = await setup(`/items?${new URLSearchParams({ game: "valheim", sort: "created", page: "3" }).toString()}`);
		expect(reloaded.state()).toEqual(before);
	});

	it("flips the direction when the active sort is chosen again and drops defaults from the URL", async () => {
		const page = await setup("/items");
		await act(async () => {
			page.get().toggleSort("name");
		});
		expect(page.state()).toMatchObject({ sort: "name", dir: "desc" });
		await act(async () => {
			page.get().toggleSort("name");
		});
		expect(page.location()).toEqual({});
	});

	it("resets to page 1 when a filter changes and clears q and filters together", async () => {
		const page = await setup("/items?page=4&q=conan&game=conan");
		await act(async () => {
			page.get().setFilter("game", "valheim");
		});
		expect(page.state()).toMatchObject({ page: 1, game: "valheim", q: "conan" });
		await act(async () => {
			page.get().clearFilters();
		});
		expect(page.location()).toEqual({});
		expect(page.get().text).toBe("");
		expect(page.get().filtered).toBe(false);
	});

	it("debounces typing into one replace write", async () => {
		const page = await setup("/items");
		vi.useFakeTimers();
		const before = page.router.history.length;
		await act(async () => {
			for (const text of ["c", "co", "con"]) {
				page.get().setText(text);
				await vi.advanceTimersByTimeAsync(SEARCH_DEBOUNCE_MS - 50);
			}
		});
		expect(page.get().text).toBe("con");
		expect(page.location()).toEqual({});
		await act(async () => {
			await vi.advanceTimersByTimeAsync(SEARCH_DEBOUNCE_MS);
		});
		expect(page.location()).toEqual({ q: "con" });
		expect(page.router.history.length).toBe(before);
	});

	it("commits pending text together with an explicit filter change", async () => {
		const page = await setup("/items");
		await act(async () => {
			page.get().setText("conan");
		});
		await act(async () => {
			page.get().setFilter("game", "conan");
		});
		expect(page.location()).toEqual({ q: "conan", game: "conan" });
	});
});

describe("list query helpers", () => {
	it("maps search state to REST query parameters and a per-view key", () => {
		const search = schema.parse({ q: "x", game: "conan", page: 2 });
		expect(toListQuery(search)).toEqual({ sort: "name", dir: "asc", page: 2, per_page: 50, q: "x", "filter[game]": "conan" });
		expect(toListQuery({ ...search, view: "table" }, ["game"])).toEqual(toListQuery(search));
		expect(toListQuery(search, ["other"])).not.toHaveProperty("filter[game]");
		expect(listQueryKey(["profiles"], search)).toEqual(["profiles", "list", toListQuery(search)]);
	});
});
