import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Button } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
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
		catalog_entry_id: null,
		text_origins: null,
		managed_by: "local",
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

function saved(overrides: Partial<Game> = {}) {
	return { ...game(overrides), image_warnings: [] };
}

describe("EditGameDialog", () => {
	afterEach(() => vi.restoreAllMocks());

	it("sends only the fields that changed", async () => {
		const patch = vi.spyOn(gamesApi, "patch").mockResolvedValue(saved({ name: "Minecraft Java" }));
		await renderWithApp(<EditGameDialog game={game()} trigger={<Button>Edit game</Button>} />);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit game" });
		expect(within(dialog).getByRole("button", { name: "Save" })).toBeDisabled();
		const name = within(dialog).getByLabelText("Name");
		await userEvent.clear(name);
		await userEvent.type(name, "Minecraft Java");
		await userEvent.click(within(dialog).getByRole("checkbox", { name: "Windows" }));
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		await waitFor(() => expect(patch).toHaveBeenCalledWith("g1", { name: "Minecraft Java", supports_windows: false }));
	});

	it("does not save a game left without a system", async () => {
		const patch = vi.spyOn(gamesApi, "patch");
		await renderWithApp(<EditGameDialog game={game({ supports_windows: false })} trigger={<Button>Edit game</Button>} />);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit game" });
		await userEvent.click(within(dialog).getByRole("checkbox", { name: "Linux" }));
		expect(within(dialog).getByRole("group", { name: "Runs on" })).toHaveAccessibleDescription(/Choose at least one system/);
		expect(within(dialog).getByRole("button", { name: "Save" })).toBeDisabled();
		expect(patch).not.toHaveBeenCalled();
	});

	it("shows a refused system change at the systems field until it is changed", async () => {
		const message = "servers of this game run on Windows hosts";
		vi.spyOn(gamesApi, "patch").mockRejectedValue(new ApiError(409, "game_system_in_use", message, "r1"));
		await renderWithApp(<EditGameDialog game={game()} trigger={<Button>Edit game</Button>} />);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit game" });
		await userEvent.click(within(dialog).getByRole("checkbox", { name: "Windows" }));
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		const systems = within(dialog).getByRole("group", { name: "Runs on" });
		await waitFor(() => expect(systems).toHaveAccessibleDescription(new RegExp(message)));
		expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
		await userEvent.click(within(dialog).getByRole("checkbox", { name: "Windows" }));
		expect(systems).not.toHaveAccessibleDescription(new RegExp(message));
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

	//#region Images
	const custom = { url: "/api/v1/games/g1/images/cover?v=2", source: "custom", custom_type: "file" } as const;
	const png = () => new File(["picture"], "mine.png", { type: "image/png" });

	async function openWith(current: Game) {
		await renderWithApp(<EditGameDialog game={current} trigger={<Button>Edit game</Button>} />);
		await userEvent.click(screen.getByRole("button", { name: "Edit game" }));
		return screen.getByRole("dialog", { name: "Edit game" });
	}

	it("says where each image comes from and notes a link the server has no copy of", async () => {
		const dialog = await openWith(
			game({ header_image: { url: "/h", source: "steam", custom_type: null }, cover_image_url: "https://img.example.test/c.png" }),
		);
		const cover = within(dialog).getByRole("group", { name: "Cover image" });
		expect(within(cover).getByText("No image")).toBeInTheDocument();
		expect(within(cover).getByRole("textbox", { name: "Cover image link" })).toHaveAccessibleDescription(/no copy of this link yet/);
		const header = within(dialog).getByRole("group", { name: "Header image" });
		expect(within(header).getByText("From Steam")).toBeInTheDocument();
		expect(within(header).queryByRole("button", { name: "Use the Steam image" })).not.toBeInTheDocument();
	});

	it("goes back to the Steam image at once", async () => {
		const reset = vi.spyOn(gamesApi, "resetImage").mockResolvedValue(game());
		const dialog = await openWith(game({ cover_image: custom }));
		expect(within(dialog).getByText("Your image")).toBeInTheDocument();
		await userEvent.click(within(dialog).getByRole("button", { name: "Use the Steam image" }));
		await waitFor(() => expect(within(dialog).queryByText("Your image")).not.toBeInTheDocument());
		expect(reset).toHaveBeenCalledWith("g1", "cover");
		expect(within(dialog).getByRole("button", { name: "Save" })).toBeDisabled();
	});

	it("uploads after the other changes, keeps a refused file for a retry and says what was saved", async () => {
		const order: string[] = [];
		vi.spyOn(gamesApi, "patch").mockImplementation(async () => {
			order.push("patch");
			return saved({ name: "Crafting" });
		});
		const upload = vi
			.spyOn(gamesApi, "uploadImage")
			.mockImplementationOnce(async () => {
				order.push("put");
				throw new ApiError(413, "unknown", "The server answered with HTTP 413", "");
			})
			.mockResolvedValue(game({ name: "Crafting", cover_image: custom }));
		const dialog = await openWith(game());
		await userEvent.clear(within(dialog).getByRole("textbox", { name: "Name" }));
		await userEvent.type(within(dialog).getByRole("textbox", { name: "Name" }), "Crafting");
		const file = png();
		await userEvent.upload(within(dialog).getByLabelText("Cover image file"), file);
		expect(within(dialog).getByRole("textbox", { name: "Cover image link" })).toBeDisabled();
		await waitFor(() => expect(within(dialog).getByRole("img", { name: "Cover image of Minecraft" }).getAttribute("src")).toMatch(/^data:image\/png/));
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		expect(await within(dialog).findByText(/Your other changes are saved. Not uploaded: cover image/)).toBeInTheDocument();
		expect(within(dialog).getByText(/at most 8 MiB$|Choose an image of at most 8 MiB/)).toBeInTheDocument();
		expect(order).toEqual(["patch", "put"]);
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
		expect(upload).toHaveBeenLastCalledWith("g1", "cover", file);
		expect(gamesApi.patch).toHaveBeenCalledTimes(1);
	});

	it("shows the warning for a link that could not be fetched", async () => {
		const link = "https://img.example.test/c.png";
		vi.spyOn(gamesApi, "patch").mockResolvedValue({
			...game({ cover_image_url: link }),
			image_warnings: [{ kind: "cover", code: "unreachable", message: "The host did not answer" }],
		});
		const dialog = await openWith(game());
		await userEvent.type(within(dialog).getByRole("textbox", { name: "Cover image link" }), link);
		await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
		expect(await within(dialog).findByText(/The host did not answer/)).toBeInTheDocument();
		expect(within(dialog).getByText("Close", { selector: "button" })).toBeInTheDocument();
	});

	it("refuses a file that is too large before sending it", async () => {
		const dialog = await openWith(game());
		const file = png();
		Object.defineProperty(file, "size", { value: 8 * 1024 * 1024 + 1 });
		await userEvent.upload(within(dialog).getByLabelText("Cover image file"), file);
		expect(within(dialog).getByRole("alert")).toHaveTextContent("at most 8 MiB");
		expect(within(dialog).getByRole("button", { name: "Save" })).toBeDisabled();
	});

	it("asks before a chosen file is thrown away", async () => {
		const dialog = await openWith(game());
		await userEvent.upload(within(dialog).getByLabelText("Cover image file"), png());
		await userEvent.keyboard("{Escape}");
		const ask = await screen.findByRole("alertdialog", { name: "Discard unsaved changes?" });
		await userEvent.click(within(ask).getByRole("button", { name: "Keep editing" }));
		expect(screen.getByRole("dialog", { name: "Edit game" })).toBeInTheDocument();
		await userEvent.keyboard("{Escape}");
		await userEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Discard" }));
		await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
	});
	//#endregion
});
