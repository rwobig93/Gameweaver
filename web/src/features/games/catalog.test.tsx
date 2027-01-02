import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { AddFromCatalogDialog } from "./AddFromCatalogDialog";
import type { Game } from "./api";
import { CatalogLinkSection } from "./CatalogLinkSection";
import { CatalogUpdatesNotice } from "./CatalogUpdatesNotice";
import { type CatalogEntry, type CatalogLink, type CatalogUpdate, catalogApi } from "./catalogApi";

const MANAGER = fakeSession({ verbs: ["game.view", "game.manage"] });
const VIEWER = fakeSession({ verbs: ["game.view"] });

function entry(id: string, name: string, overrides: Partial<CatalogEntry> = {}): CatalogEntry {
	return {
		id,
		slug: id,
		name,
		description: "",
		source_kind: "manual",
		steam_server_app_id: null,
		supports_linux: true,
		supports_windows: true,
		tested: false,
		min_woven_version: "1.0.0",
		added: false,
		game_id: null,
		linked: false,
		removed: false,
		java_min_major: null,
		eula_url: null,
		...overrides,
	};
}

function game(overrides: Partial<Game> = {}): Game {
	return { id: "g1", name: "Minecraft", managed_by: "local", catalog_entry_id: null, default_profile_id: "p1", ...overrides } as Game;
}

function preview(overrides: Partial<CatalogLink> = {}): CatalogLink {
	return {
		entry_id: "minecraft-java",
		entry_name: "Minecraft Java",
		default_version: 4,
		moved: { resources: [] },
		admin_reasons: [],
		shared_profile_id: null,
		servers: 2,
		servers_assigned: 1,
		profiles_changed: 1,
		servers_with_new_issues: 1,
		servers_missing_ports: 1,
		missing_ports: [{ server_id: "s1", server_name: "Survival", roles: ["query"] }],
		paths_changed: ["world"],
		not_moved: [{ location: "ports.game", message: "the port of the entry applies" }],
		...overrides,
	};
}

function update(overrides: Partial<CatalogUpdate> = {}): CatalogUpdate {
	return {
		game_id: "g1",
		game_name: "Minecraft",
		digest: "abc",
		reason: "paths_changed",
		held_at: null,
		details: [{ server_id: "s1", server_name: "Survival", problems: ["the world moves"] }],
		hidden_servers: 2,
		...overrides,
	};
}

describe("catalog", () => {
	afterEach(() => vi.restoreAllMocks());

	it("lists the catalog with search, system filter, marks and license, and adds a game", async () => {
		vi.spyOn(catalogApi, "entries").mockResolvedValue([
			entry("minecraft-java", "Minecraft Java", { eula_url: "https://example.test/eula", java_min_major: 25 }),
			entry("valheim", "Valheim", { tested: true, supports_windows: false, added: true, game_id: "g2" }),
		]);
		const add = vi.spyOn(catalogApi, "add").mockResolvedValue(game());
		const added = vi.fn();
		await renderWithApp(<AddFromCatalogDialog onAdded={added} />, "/", MANAGER);
		await userEvent.click(screen.getByRole("button", { name: "Add from catalog" }));
		const list = await screen.findByRole("list", { name: "Games of the catalog" });
		const [minecraft, valheim] = within(list).getAllByRole("listitem");
		expect(minecraft).toHaveTextContent("Untested");
		expect(valheim).not.toHaveTextContent("Untested");
		expect(valheim).toHaveTextContent("Already added");
		expect(within(list).getByRole("link", { name: "License of Minecraft Java (opens in a new tab)" })).toHaveAttribute("href", "https://example.test/eula");
		expect(screen.getByText(/nobody has run a server/)).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);

		await userEvent.click(screen.getByRole("button", { name: "Windows" }));
		expect(within(list).getAllByRole("listitem")).toHaveLength(1);
		await userEvent.type(screen.getByLabelText("Search the catalog"), "zzz");
		expect(screen.getByText("No game of the catalog matches.")).toBeInTheDocument();
		await userEvent.clear(screen.getByLabelText("Search the catalog"));
		await userEvent.click(screen.getByRole("button", { name: "Add Minecraft Java" }));
		expect(add).toHaveBeenCalledWith("minecraft-java");
		await vi.waitFor(() => expect(added).toHaveBeenCalled());
	});

	it("adds all missing games after a question and leads to the run", async () => {
		vi.spyOn(catalogApi, "entries").mockResolvedValue([
			entry("a", "Alpha"),
			entry("b", "Beta"),
			entry("c", "Gamma", { removed: true }),
			entry("d", "Delta", { added: true, game_id: "g2" }),
		]);
		const addAll = vi
			.spyOn(catalogApi, "addAll")
			.mockRejectedValueOnce(new ApiError(409, "conflict", "being added already", "r1"))
			.mockResolvedValue("r5");
		const { router } = await renderWithApp(<AddFromCatalogDialog onAdded={vi.fn()} />, "/", MANAGER);
		await userEvent.click(screen.getByRole("button", { name: "Add from catalog" }));
		expect(await screen.findAllByText("Removed here")).toHaveLength(1);
		await userEvent.click(screen.getByRole("button", { name: "Add all (2)" }));
		const question = screen.getByRole("alertdialog", { name: "Add all games of the catalog?" });
		expect(question).toHaveTextContent("2 games will be added");
		expect(within(question).getByRole("checkbox", { name: "Include removed games (1)" })).not.toBeChecked();
		expect(await axeViolations()).toEqual([]);

		await userEvent.click(within(question).getByRole("button", { name: "Add 2 games" }));
		expect(addAll).toHaveBeenLastCalledWith(false);
		expect(await screen.findByText("being added already")).toBeInTheDocument();
		await userEvent.click(within(question).getByRole("checkbox"));
		await userEvent.click(within(question).getByRole("button", { name: "Add 3 games" }));
		expect(addAll).toHaveBeenLastCalledWith(true);
		await vi.waitFor(() => expect(router.state.location.pathname).toBe("/admin/jobs/runs/r5"));
	});

	it("offers no adding of all games when none is missing", async () => {
		const entries = vi.spyOn(catalogApi, "entries").mockResolvedValue([entry("a", "Alpha", { added: true, game_id: "g1" })]);
		const { unmount } = await renderWithApp(<AddFromCatalogDialog onAdded={vi.fn()} />, "/", MANAGER);
		await userEvent.click(screen.getByRole("button", { name: "Add from catalog" }));
		await screen.findByText("Already added");
		expect(screen.queryByRole("button", { name: /Add all/ })).not.toBeInTheDocument();
		unmount();

		// Only removed games are left: nothing is added before somebody says so
		entries.mockResolvedValue([entry("c", "Gamma", { removed: true })]);
		await renderWithApp(<AddFromCatalogDialog onAdded={vi.fn()} />, "/", MANAGER);
		await userEvent.click(screen.getByRole("button", { name: "Add from catalog" }));
		await userEvent.click(await screen.findByRole("button", { name: "Add all" }));
		expect(screen.getByRole("button", { name: "Add games" })).toBeDisabled();
		await userEvent.click(screen.getByRole("checkbox", { name: "Include removed games (1)" }));
		expect(screen.getByRole("button", { name: "Add 1 game" })).toBeEnabled();
	});

	it("shows why updates wait and accepts only one that changes paths", async () => {
		vi.spyOn(catalogApi, "updates").mockResolvedValue([update(), update({ game_id: "g2", game_name: "Valheim", reason: "missing_ports" })]);
		const accept = vi.spyOn(catalogApi, "accept").mockResolvedValue();
		await renderWithApp(<CatalogUpdatesNotice />, "/", MANAGER);
		expect(await screen.findByRole("list", { name: "Why the update of Minecraft waits" })).toHaveTextContent("2 more servers you cannot see");
		expect(screen.getAllByRole("link", { name: "Survival" })).toHaveLength(2);
		expect(screen.queryByRole("button", { name: "Accept the update of Valheim" })).not.toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
		await userEvent.click(screen.getByRole("button", { name: "Accept the update of Minecraft" }));
		expect(accept).not.toHaveBeenCalled();
		await userEvent.click(screen.getByRole("button", { name: "Accept update" }));
		expect(accept).toHaveBeenCalledWith("g1", "abc");
	});

	it("asks for no updates without the permission to change games", async () => {
		const updates = vi.spyOn(catalogApi, "updates").mockResolvedValue([update()]);
		await renderWithApp(<CatalogUpdatesNotice />, "/", VIEWER);
		expect(updates).not.toHaveBeenCalled();
		expect(screen.queryByText(/not applied/)).not.toBeInTheDocument();
	});

	it("previews what linking changes before it links", async () => {
		vi.spyOn(catalogApi, "entries").mockResolvedValue([entry("minecraft-java", "Minecraft Java", { added: true, game_id: "g1" })]);
		vi.spyOn(catalogApi, "linkPreview").mockResolvedValue(preview());
		const link = vi.spyOn(catalogApi, "link").mockResolvedValue(preview());
		await renderWithApp(<CatalogLinkSection game={game()} />, "/", MANAGER);
		await userEvent.click(await screen.findByRole("button", { name: "Link to the catalog" }));
		expect(await screen.findByRole("list", { name: "Servers without a port" })).toHaveTextContent("Survival: query");
		expect(screen.getByRole("list", { name: "Changed paths" })).toHaveTextContent("world");
		expect(screen.getByRole("list", { name: "Changes that are lost" })).toHaveTextContent("ports.game");
		expect(screen.getByText(/1 server would get new configuration problems/)).toBeInTheDocument();
		expect(link).not.toHaveBeenCalled();
		expect(await axeViolations()).toEqual([]);
		await userEvent.click(screen.getByRole("button", { name: "Link game" }));
		expect(link).toHaveBeenCalledWith("g1", expect.objectContaining({ entry_id: "minecraft-java", default_version: 4 }));
	});

	it("does not offer a link that needs the permission to manage settings", async () => {
		vi.spyOn(catalogApi, "entries").mockResolvedValue([entry("minecraft-java", "Minecraft Java", { added: true, game_id: "g1" })]);
		vi.spyOn(catalogApi, "linkPreview").mockResolvedValue(preview({ admin_reasons: ["launch arguments"] }));
		await renderWithApp(<CatalogLinkSection game={game()} />, "/", MANAGER);
		await userEvent.click(await screen.findByRole("button", { name: "Link to the catalog" }));
		expect(await screen.findByText(/permission to manage settings/)).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Link game" })).toBeDisabled();
	});

	it("marks a linked game and unlinks it after a confirmation", async () => {
		vi.spyOn(catalogApi, "entries").mockResolvedValue([entry("minecraft-java", "Minecraft Java", { added: true, game_id: "g1", linked: true })]);
		const unlink = vi.spyOn(catalogApi, "unlink").mockResolvedValue();
		await renderWithApp(<CatalogLinkSection game={game({ managed_by: "catalog", catalog_entry_id: "minecraft-java" })} />, "/", MANAGER);
		expect(screen.getByText(/follows the game catalog/)).toBeInTheDocument();
		expect(await screen.findByText("Untested")).toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "Unlink from the catalog" }));
		await userEvent.click(screen.getByRole("button", { name: "Unlink" }));
		expect(unlink).toHaveBeenCalledWith("g1");
	});

	it("offers no link or unlink without the permission, and says when there is no entry", async () => {
		vi.spyOn(catalogApi, "entries").mockRejectedValue(new ApiError(403, "forbidden", "no", ""));
		await renderWithApp(<CatalogLinkSection game={game({ managed_by: "catalog" })} />, "/", VIEWER);
		expect(screen.getByText(/follows the game catalog/)).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: /link/i })).not.toBeInTheDocument();
	});

	it("says when the catalog has no entry for a game", async () => {
		vi.spyOn(catalogApi, "entries").mockResolvedValue([]);
		await renderWithApp(<CatalogLinkSection game={game()} />, "/", MANAGER);
		expect(await screen.findByText("The catalog has no entry for this game.")).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Link to the catalog" })).not.toBeInTheDocument();
	});
});
