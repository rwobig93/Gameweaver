import { fireEvent, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { type Game, gamesApi } from "./api";
import { type CatalogEntry, catalogApi } from "./catalogApi";
import { GamesPage } from "./GamesPage";

function game(id: string, name: string, overrides: Partial<Game> = {}): Game {
	return {
		id,
		name,
		slug: id,
		source_kind: "manual",
		cover_image_url: "",
		header_image_url: "",
		catalog_entry_id: null,
		text_origins: null,
		managed_by: "local",
		cover_image: { url: null, source: null, custom_type: null },
		header_image: { url: null, source: null, custom_type: null },
		created_at: "2026-01-01T00:00:00Z",
		updated_at: "2026-01-02T00:00:00Z",
		default_profile_id: null,
		description: "",
		developers: [],
		genres: [],
		publishers: [],
		latest_version: "1.0",
		latest_version_checked_at: null,
		steam_app_id: null,
		steam_server_app_id: null,
		store_url: "",
		supports_linux: true,
		supports_windows: false,
		...overrides,
	};
}

describe("GamesPage", () => {
	beforeEach(() => {
		localStorage.clear();
		vi.spyOn(catalogApi, "entries").mockResolvedValue([]);
		vi.spyOn(gamesApi, "list").mockResolvedValue({
			items: [
				game("g1", "Minecraft", { cover_image: { url: "/api/v1/games/g1/images/cover?v=1", source: "steam", custom_type: null } }),
				game("g2", "Valheim"),
			],
			page: 1,
			per_page: 50,
			total: 2,
		});
	});
	afterEach(() => vi.restoreAllMocks());

	it("offers adding games only to those who may change them", async () => {
		vi.spyOn(catalogApi, "updates").mockResolvedValue([]);
		const viewer = await renderWithApp(<GamesPage />, "/", fakeSession({ verbs: ["game.view"] }));
		await screen.findByRole("list", { name: "Games" });
		for (const name of ["Add from catalog", "Create game", "Import"]) {
			expect(screen.queryByRole("button", { name })).not.toBeInTheDocument();
		}
		viewer.unmount();
		await renderWithApp(<GamesPage />, "/", fakeSession({ verbs: ["game.manage"] }));
		expect(await screen.findByRole("button", { name: "Add from catalog" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Create game" })).toBeInTheDocument();
	});

	it("shows a poster grid with each game as a link and sends URL filters to the API", async () => {
		await renderWithApp(<GamesPage />, "/?source=steam&os=linux");
		const grid = await screen.findByRole("list", { name: "Games" });
		expect(grid.querySelectorAll("a")).toHaveLength(2);
		expect(screen.getByRole("link", { name: "Minecraft" })).toHaveAccessibleDescription("Linux");
		const search = vi.mocked(gamesApi.list).mock.calls[0]?.[0];
		expect(search).toMatchObject({ source: "steam", os: "linux" });
		expect(screen.getByRole("button", { name: "Steam" })).toHaveAttribute("aria-pressed", "true");
	});

	it("hides names over posters that have an image when the names switch is off", async () => {
		await renderWithApp(<GamesPage />);
		await screen.findByRole("list", { name: "Games" });
		expect(screen.getAllByText("Minecraft")).toHaveLength(1);
		await userEvent.click(screen.getByRole("switch", { name: "Show names" }));
		expect(screen.queryByText("Minecraft")).not.toBeInTheDocument();
		expect(screen.getByRole("link", { name: "Minecraft" })).toBeInTheDocument();
		expect(localStorage.getItem("gw.games-names")).toBe("hidden");
		// A game on the default picture keeps its name, also after a failed load
		expect(screen.getByText("Valheim")).toBeInTheDocument();
		fireEvent.error(screen.getByRole("link", { name: "Minecraft" }).querySelector("img") as HTMLImageElement);
		expect(screen.getByText("Minecraft")).toBeInTheDocument();
	});

	it("tells two entries of one game apart, also with the names hidden", async () => {
		const art: Partial<Game> = { cover_image: { url: "/api/v1/games/g1/images/cover?v=1", source: "steam", custom_type: null } };
		vi.mocked(gamesApi.list).mockResolvedValue({
			items: [game("g1", "Valheim", art), game("g2", "Valheim", { ...art, supports_linux: false, supports_windows: true })],
			page: 1,
			per_page: 50,
			total: 2,
		});
		localStorage.setItem("gw.games-names", "hidden");
		await renderWithApp(<GamesPage />);
		const [linux, windows] = await screen.findAllByRole("link", { name: "Valheim" });
		expect(linux).toHaveAccessibleDescription("Linux");
		expect(windows).toHaveAccessibleDescription("Windows");
	});

	it("switches to the table view and remembers it", async () => {
		await renderWithApp(<GamesPage />);
		await userEvent.click(await screen.findByRole("button", { name: "Table" }));
		expect(await screen.findByRole("table", { name: "Games" })).toBeInTheDocument();
		expect(localStorage.getItem("gw.games-view")).toBe("table");
	});

	it("marks the games whose catalog entry nobody ran, in both views", async () => {
		const entry = (id: string, tested: boolean) => ({ id, tested }) as CatalogEntry;
		vi.mocked(catalogApi.entries).mockResolvedValue([entry("minecraft", true), entry("valheim", false)]);
		vi.mocked(gamesApi.list).mockResolvedValue({
			items: [game("g1", "Minecraft", { catalog_entry_id: "minecraft" }), game("g2", "Valheim", { catalog_entry_id: "valheim" }), game("g3", "Own")],
			page: 1,
			per_page: 50,
			total: 3,
		});
		await renderWithApp(<GamesPage />);
		expect(await screen.findAllByText("Untested")).toHaveLength(1);
		expect(screen.getByRole("link", { name: "Valheim" })).toHaveAccessibleDescription("Linux Untested");
		await userEvent.click(screen.getByRole("button", { name: "Table" }));
		expect(await screen.findByRole("row", { name: /Valheim Untested/ })).toBeInTheDocument();
		expect(screen.getAllByText("Untested")).toHaveLength(1);
	});

	it("shows the server error with a retry", async () => {
		const { ApiError } = await import("@/lib/api/errors");
		vi.mocked(gamesApi.list).mockRejectedValue(new ApiError(500, "internal", "the catalog is unavailable", "r9"));
		await renderWithApp(<GamesPage />);
		expect(await screen.findByRole("alert")).toHaveTextContent("the catalog is unavailable");
	});
});
