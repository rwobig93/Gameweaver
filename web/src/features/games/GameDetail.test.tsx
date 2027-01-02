import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import { type Game, gamesApi, type SavedGame, type TextOrigins } from "./api";
import { catalogApi } from "./catalogApi";
import { GameDetail } from "./GameDetail";

const ORIGINS: TextOrigins = { description: "steam", developers: "edited", publishers: null, genres: "steam" };

function game(overrides: Partial<Game> = {}): Game {
	return {
		id: "g1",
		name: "Valheim",
		slug: "valheim",
		source_kind: "steam",
		cover_image_url: "",
		header_image_url: "",
		catalog_entry_id: "valheim",
		managed_by: "catalog",
		cover_image: { url: null, source: null, custom_type: null },
		header_image: { url: null, source: null, custom_type: null },
		created_at: "2026-01-01T00:00:00Z",
		updated_at: "2026-01-02T00:00:00Z",
		default_profile_id: null,
		description: "A <b>fine</b> game",
		developers: ["Mine"],
		genres: ["RPG"],
		publishers: [],
		latest_version: "1.0",
		latest_version_checked_at: null,
		steam_app_id: 892970,
		steam_server_app_id: 896660,
		store_url: "",
		supports_linux: true,
		supports_windows: true,
		text_origins: ORIGINS,
		...overrides,
	};
}

async function show(shown: Game): Promise<void> {
	vi.spyOn(gamesApi, "get").mockResolvedValue(shown);
	vi.spyOn(gamesApi, "versions").mockResolvedValue([]);
	vi.spyOn(catalogApi, "updates").mockResolvedValue([]);
	vi.spyOn(catalogApi, "entries").mockResolvedValue([]);
	await renderWithApp(<GameDetail gameId="g1" />);
	await screen.findByRole("heading", { name: "Valheim" });
}

describe("GameDetail", () => {
	afterEach(() => vi.restoreAllMocks());

	it("says where the texts come from and shows those of Steam as plain text", async () => {
		await show(game());
		expect(screen.getByText("Steam (description, genres), Edited here (developers)")).toBeInTheDocument();
		expect(screen.getByText("A <b>fine</b> game")).toBeInTheDocument();
	});

	it("says nothing about the source of a local game and keeps the markup of its text", async () => {
		await show(game({ text_origins: null, managed_by: "local", catalog_entry_id: null }));
		expect(screen.queryByText("Source of the texts")).not.toBeInTheDocument();
		expect(await screen.findByText("fine")).toBeInTheDocument();
	});

	it("sends an emptied text, which brings the one of the source back", async () => {
		await show(game({ text_origins: { ...ORIGINS, description: "edited" }, description: "Mine" }));
		const answer = { ...game({ description: "Of Steam" }), image_warnings: [] } as SavedGame;
		const patch = vi.spyOn(gamesApi, "patch").mockResolvedValue(answer);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		const field = await screen.findByRole("textbox", { name: "Description" });
		expect(field).toHaveAccessibleDescription("Empty brings the text of the source back");
		await userEvent.clear(field);
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		await waitFor(() => expect(patch).toHaveBeenCalledWith("g1", { description: "" }));
	});
});
