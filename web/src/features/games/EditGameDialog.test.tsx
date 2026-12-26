import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Button } from "@/components/ui";
import { renderWithApp } from "@/test/renderApp";
import { type Game, gamesApi } from "./api";
import { changesOf, EditGameDialog } from "./EditGameDialog";

function game(overrides: Partial<Game> = {}): Game {
	return {
		id: "g1",
		name: "Minecraft",
		slug: "minecraft",
		source_kind: "manual",
		cover_image_url: "",
		header_image_url: "",
		cover_image: { url: null, source: null, custom_type: null },
		header_image: { url: null, source: null, custom_type: null },
		created_at: "2026-01-01T00:00:00Z",
		updated_at: "2026-01-02T00:00:00Z",
		default_profile_id: null,
		description: "",
		developers: ["Mojang"],
		genres: [],
		publishers: [],
		latest_version: "1.0",
		latest_version_checked_at: null,
		steam_app_id: null,
		steam_server_app_id: null,
		store_url: "",
		supports_linux: true,
		supports_windows: true,
		...overrides,
	};
}

describe("EditGameDialog", () => {
	afterEach(() => vi.restoreAllMocks());

	it("sends only the fields that changed", async () => {
		const patch = vi.spyOn(gamesApi, "patch").mockResolvedValue(game({ name: "Minecraft Java" }));
		await renderWithApp(<EditGameDialog game={game()} trigger={<Button>Edit game</Button>} />);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit game" });
		expect(within(dialog).getByRole("button", { name: "Save" })).toBeDisabled();
		const name = within(dialog).getByLabelText("Name");
		await userEvent.clear(name);
		await userEvent.type(name, "Minecraft Java");
		await userEvent.click(within(dialog).getByRole("switch", { name: "Runs on Windows" }));
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		await waitFor(() => expect(patch).toHaveBeenCalledWith("g1", { name: "Minecraft Java", supports_windows: false }));
	});

	it("shows the server's refusal and keeps the dialog open", async () => {
		vi.spyOn(gamesApi, "patch").mockRejectedValue(new Error("slug taken"));
		await renderWithApp(<EditGameDialog game={game()} trigger={<Button>Edit game</Button>} />);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit game" });
		await userEvent.type(within(dialog).getByLabelText("Genres"), "sandbox");
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		expect(await within(dialog).findByRole("alert")).toBeInTheDocument();
	});
});

describe("changesOf", () => {
	const draft = {
		name: "Minecraft",
		slug: "minecraft",
		description: "",
		appId: "",
		serverAppId: "",
		storeUrl: "",
		coverUrl: "",
		headerUrl: "",
		developers: "Mojang",
		publishers: "",
		genres: "",
		linux: true,
		windows: true,
	};

	it("is empty for an untouched draft and lists credits as arrays", () => {
		expect(changesOf(game(), draft)).toEqual({});
		expect(changesOf(game(), { ...draft, developers: "Mojang, Microsoft", storeUrl: " https://store.example.test " })).toEqual({
			developers: ["Mojang", "Microsoft"],
			store_url: "https://store.example.test",
		});
	});
});
