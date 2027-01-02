import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { gamesApi } from "@/features/games/api";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { type Profile, profilesApi } from "./api";
import type { Definition } from "./definition";
import { discoveryApi } from "./discoveryApi";
import { ProfileDetail } from "./ProfileDetail";

const DEFINITION: Definition = {
	schema_version: 1,
	resources: [
		{
			key: "server.properties",
			kind: "config_file",
			content: "ini",
			path_linux: "server.properties",
			items: [{ key: "motd", value: "hello", friendly_name: "Message" }],
		},
	],
	launch: [
		{ key: "db", os: "linux", executable: "db.sh", args: [], priority: 0 },
		{ key: "game", os: "linux", executable: "game.sh", args: [], priority: 1 },
	],
};

function profile(overrides: Partial<Profile> = {}): Profile {
	return {
		id: "p1",
		allow_auto_delete: false,
		created_at: "2026-01-01T00:00:00Z",
		definition: DEFINITION as never,
		game_id: "g1",
		kind: "default",
		name: "Minecraft default",
		origin: "native",
		owner_id: null,
		review_required: false,
		schema_version: 1,
		updated_at: "2026-01-01T00:00:00Z",
		version: 3,
		warnings: [],
		...overrides,
	};
}

async function renderDetail(tab: "config" | "startup" = "config") {
	return renderWithApp(<ProfileDetail profileId="p1" tab={tab} onTabChange={() => undefined} />);
}

describe("ProfileDetail", () => {
	beforeEach(() => {
		vi.spyOn(gamesApi, "get").mockResolvedValue({ id: "g1", name: "Minecraft" } as never);
		vi.spyOn(discoveryApi, "overview").mockRejectedValue(new ApiError(403, "forbidden", "no", ""));
	});
	afterEach(() => vi.restoreAllMocks());

	it("keeps edits as a draft until Save, then saves against the version that was read", async () => {
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		const save = vi.spyOn(profilesApi, "save").mockResolvedValue(profile({ version: 4 }));
		await renderDetail();
		const field = await screen.findByLabelText("Message");
		expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();

		await userEvent.clear(field);
		await userEvent.type(field, "welcome");
		expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "Save" }));

		expect(save).toHaveBeenCalledTimes(1);
		const [target, changes] = save.mock.calls[0] ?? [];
		expect(target).toMatchObject({ id: "p1", version: 3 });
		expect(JSON.stringify(changes?.document)).toContain("welcome");
		expect(await screen.findByText("All changes saved")).toBeInTheDocument();
	});

	it("maps a validation answer onto the setting it names", async () => {
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		vi.spyOn(profilesApi, "save").mockRejectedValue(
			new ApiError(400, "validation", "1 validation issue(s); first: resources[0].items[0].value: unknown placeholder {{gw.nope}}", "r1"),
		);
		await renderDetail();
		await userEvent.type(await screen.findByLabelText("Message"), "x");
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		const alerts = await screen.findAllByText(/unknown placeholder/);
		expect(alerts.length).toBeGreaterThanOrEqual(2);
	});

	it("offers to reload when the profile changed elsewhere", async () => {
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		vi.spyOn(profilesApi, "save").mockRejectedValue(new ApiError(412, "version_conflict", "the profile changed", "r2"));
		await renderDetail();
		await userEvent.type(await screen.findByLabelText("Message"), "x");
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		expect(await screen.findByRole("button", { name: "Discard my changes and reload" })).toBeInTheDocument();
	});

	it("says which step runs only before the first start", async () => {
		const create = { key: "create", executable: "game.sh", args: [], priority: 2, first_start: { creates: "saves/world.zip" } };
		const definition = { ...DEFINITION, launch: [...DEFINITION.launch, create] };
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile({ definition: definition as never }));
		await renderDetail("startup");
		expect(await screen.findByText("Runs before the first start, while saves/world.zip is missing")).toBeInTheDocument();
	});

	it("names the files that make the step before the first start unnecessary", async () => {
		const first = { creates: "saves/world.zip", unless: "saves/*.zip" };
		const create = { key: "create", executable: "game.sh", args: [], priority: 2, first_start: first };
		const definition = { ...DEFINITION, launch: [...DEFINITION.launch, create] };
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile({ definition: definition as never }));
		await renderDetail("startup");
		const text = "Runs before the first start, while saves/world.zip is missing and there is no file like saves/*.zip";
		expect(await screen.findByText(text)).toBeInTheDocument();
	});

	it("saves the launch order chosen with the Move buttons", async () => {
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		const save = vi.spyOn(profilesApi, "save").mockResolvedValue(profile({ version: 4 }));
		await renderDetail("startup");
		const list = await screen.findByRole("list", { name: "Launch steps in start order" });
		expect(within(list).getAllByRole("listitem")).toHaveLength(2);
		await userEvent.click(screen.getByRole("button", { name: "Move game up" }));
		await userEvent.click(screen.getByRole("button", { name: "Save" }));

		const document = save.mock.calls[0]?.[1].document as Definition;
		expect(document.launch.map((step) => [step.key, step.priority])).toEqual([
			["game", 0],
			["db", 1],
		]);
	});

	it("sets and clears the folder a launch step starts in", async () => {
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		const save = vi.spyOn(profilesApi, "save").mockResolvedValue(profile({ version: 4 }));
		await renderDetail("startup");
		const change = async (folder: string) => {
			await userEvent.click(await screen.findByRole("button", { name: "Edit game" }));
			const field = screen.getByLabelText("Working folder");
			await userEvent.clear(field);
			if (folder) {
				await userEvent.type(field, folder);
			}
			await userEvent.click(screen.getByRole("button", { name: "Apply" }));
			await userEvent.click(screen.getByRole("button", { name: "Save" }));
			const document = save.mock.lastCall?.[1].document as Definition;
			return document.launch.find((step) => step.key === "game")?.working_dir;
		};
		expect(await change(" bin64 ")).toBe("bin64");
		expect(await change("")).toBeNull();
	});

	it("shows an error with a retry when the profile cannot be loaded", async () => {
		vi.spyOn(profilesApi, "get").mockRejectedValue(new ApiError(404, "not_found", "no such profile", "r3"));
		await renderDetail();
		expect(await screen.findByRole("alert")).toHaveTextContent("no such profile");
		expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
	});

	it("shows provenance from the preview for a shared profile and records edits as patches", async () => {
		const shared = profile({ kind: "shared", definition: { schema_version: 1, resources: [], launch: [] } as never });
		vi.spyOn(profilesApi, "get").mockResolvedValue(shared);
		vi.spyOn(profilesApi, "preview").mockResolvedValue({
			issues: [],
			warnings: [],
			resolved: {
				resources: [
					{
						key: "server.properties",
						kind: "config_file",
						content: "ini",
						provenance: "game_default",
						items: [{ item: { key: "motd", value: "hello", friendly_name: "Message" }, provenance: "game_default" }],
					},
				],
				launch: [],
			},
		});
		const save = vi.spyOn(profilesApi, "save").mockResolvedValue(shared);
		await renderDetail();
		expect(await screen.findByText("Default")).toBeInTheDocument();
		await userEvent.type(screen.getByLabelText("Message"), "!");
		expect(screen.getByText("Shared")).toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		expect(JSON.stringify(save.mock.calls[0]?.[1].document)).toContain('"value":"hello!"');
	});

	it("lists the warnings of the profile", async () => {
		const warnings = [{ location: "resources.cfg", code: "overlap", message: "/a holds /a/b" }];
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile({ warnings }));
		await renderDetail();
		expect(await screen.findByText("/a holds /a/b")).toBeInTheDocument();
	});

	it("shows the default profile of a linked game read only and says where to change things", async () => {
		vi.mocked(gamesApi.get).mockResolvedValue({ id: "g1", name: "Minecraft", managed_by: "catalog" } as never);
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile({ review_required: true }));
		const create = vi.spyOn(profilesApi, "createShared").mockResolvedValue(profile({ id: "p2", kind: "shared" }));
		await renderWithApp(<ProfileDetail profileId="p1" tab="config" onTabChange={() => undefined} />, "/", fakeSession({ verbs: ["game.manage"] }));
		expect(await screen.findByText("From the catalog")).toBeInTheDocument();
		expect(screen.getByLabelText("Message")).toHaveAttribute("readonly");
		expect(screen.queryByLabelText("Profile name")).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Mark as reviewed" })).not.toBeInTheDocument();
		expect(screen.getByRole("link", { name: "Change for one server" })).toBeInTheDocument();
		expect(screen.getByRole("link", { name: "Unlink on the game page" })).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
		await userEvent.click(screen.getByRole("button", { name: "Make a shared profile" }));
		expect(create).toHaveBeenCalledWith("g1", "Minecraft changes");
	});

	it("offers no change of a linked game to somebody without the permission", async () => {
		vi.mocked(gamesApi.get).mockResolvedValue({ id: "g1", name: "Minecraft", managed_by: "upstream" } as never);
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		await renderWithApp(<ProfileDetail profileId="p1" tab="startup" onTabChange={() => undefined} />, "/", fakeSession());
		expect(await screen.findByText("From the upstream catalog")).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Make a shared profile" })).not.toBeInTheDocument();
		expect(screen.queryByRole("link", { name: "Unlink on the game page" })).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Add launch step" })).not.toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Move game up" })).toBeDisabled();
	});

	it("saves the stop settings and the profile folder, and keeps what the form does not show", async () => {
		const stop = { method: "stdin", command: "quit", before: ["save"], graceful_timeout_secs: 30 };
		const definition = { ...DEFINITION, stop, mods: { kept: true } };
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile({ definition: definition as never }));
		const save = vi.spyOn(profilesApi, "save").mockResolvedValue(profile({ version: 4 }));
		await renderDetail("startup");
		await userEvent.type(await screen.findByLabelText("Stop command"), " now");
		await userEvent.type(screen.getByLabelText("Profile folder on Linux"), "data");
		expect(screen.queryByLabelText("Steam branch on Linux")).not.toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "Save" }));

		expect(save.mock.calls[0]?.[1].document).toEqual({ ...definition, stop: { ...stop, command: "quit now" }, profile_folder: { linux: "data" } });
	});

	it("offers the Steam branch for a Steam game and shows a refusal at its field", async () => {
		vi.mocked(gamesApi.get).mockResolvedValue({ id: "g1", name: "Minecraft", source_kind: "steam" } as never);
		vi.spyOn(profilesApi, "get").mockResolvedValue(profile());
		vi.spyOn(profilesApi, "save").mockRejectedValue(new ApiError(400, "validation", "1 validation issue(s): steam_branch.linux: not a branch", "r4"));
		await renderDetail("startup");
		const branch = await screen.findByLabelText("Steam branch on Linux");
		await userEvent.type(branch, "-x");
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		await screen.findAllByText(/not a branch/);
		expect(branch).toHaveAccessibleDescription(/not a branch/);
	});

	it.each([
		{ session: fakeSession({ verbs: ["profile.edit"] }), locked: true },
		{ session: fakeSession({ verbs: ["profile.edit", "settings.manage"] }), locked: false },
	])("locks the stop method of a shared profile without settings.manage: $locked", async ({ session, locked }) => {
		const shared = profile({ kind: "shared", definition: { schema_version: 1, resources: [], launch: [] } as never });
		vi.spyOn(profilesApi, "get").mockResolvedValue(shared);
		vi.spyOn(profilesApi, "preview").mockResolvedValue({
			issues: [],
			warnings: [],
			resolved: { resources: [], launch: [], stop: { method: "stdin", command: "quit", graceful_timeout_secs: 30 } },
		});
		const save = vi.spyOn(profilesApi, "save").mockResolvedValue(shared);
		await renderWithApp(<ProfileDetail profileId="p1" tab="startup" onTabChange={() => undefined} />, "/", session);
		const command = await screen.findByLabelText("Stop command");
		expect(command).toHaveValue("quit");
		expect(command.hasAttribute("disabled")).toBe(locked);
		expect(screen.queryByText(/needs the settings.manage permission/) !== null).toBe(locked);
		await userEvent.type(screen.getByLabelText("Stop time limit (seconds)"), "45");
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		expect(save.mock.calls[0]?.[1].document).toMatchObject({ stop: { graceful_timeout_secs: 45 } });
		expect(save.mock.calls[0]?.[1].document).not.toHaveProperty("stop.method");
	});
});
