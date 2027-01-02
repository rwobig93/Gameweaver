import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { hostsApi } from "@/features/hosts/api";
import { DefinitionEdit, type Resolved } from "@/features/profiles/definition";
import { ApiError } from "@/lib/api/errors";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { type Activity, backupsApi, type EffectiveConfig, filesApi, type Game, type Server, serversApi } from "./api";
import { rowsOfEffective } from "./configRows";
import { degradedSteps, hostAddress, steamConnectUrl } from "./connect";
import { consoleSteps } from "./launchSteps";
import type { Viewer } from "./permissions";
import { ServerDetailPage, type ServerTab } from "./ServerDetailPage";
import { serversSearchSchema } from "./ServersPage";
import { joinPath, languageOf, parentOf } from "./tabs/FilesTab";

/** Rows of a small effective configuration with one value patched by the server's override. */
function configRows() {
	const resolved = {
		resources: [
			{
				key: "props",
				kind: "config_file",
				content: "ini",
				provenance: "game_default",
				items: [
					{ item: { key: "motd", value: "hello" }, provenance: "game_default" },
					{ item: { key: "difficulty", value: "easy" }, provenance: "game_default" },
				],
			},
		],
		launch: [],
	} as unknown as Resolved;
	const overlay = DefinitionEdit.setOverlayValue(
		DefinitionEdit.emptyOverlay(),
		rowsOfEffective(resolved, DefinitionEdit.emptyOverlay())[0] as never,
		"patched",
	);
	return rowsOfEffective(resolved, overlay);
}

const topics = new Map<string, (payload: EventPayload, seq: number) => void>();

vi.mock("@/lib/ws/useTopic", () => ({
	useTopic: (topic: string | null, onEvent: (payload: EventPayload, seq: number) => void) => {
		if (topic) {
			topics.set(topic, onEvent);
		}
		return { kind: "live", lastSeenAt: 1 };
	},
}));

const ADMIN: Viewer = { userId: "u1", admin: true, verbs: [] };

function server(over: Partial<Server> = {}): Server {
	return {
		id: "s1",
		name: "Alpha",
		owner_id: "u1",
		host_id: "h1",
		game_id: "g1",
		override_profile_id: "p1",
		shared_profile_id: null,
		desired_state: "stopped",
		actual_state: "stopped",
		state_reason: null,
		state_changed_at: null,
		build_version: "100",
		available_version: "100",
		config_revision: 1,
		ports: { game: 25565, peer: null, query: null, rcon: null },
		password_set: true,
		admin_password_set: false,
		rcon_password_set: false,
		game_token_set: false,
		is_private: false,
		eula_accepted_at: null,
		eula_accepted_by: null,
		max_players: 10,
		memory_min_mb: null,
		memory_max_mb: null,
		deleting: false,
		generated_passwords: [],
		missing_values: [],
		missing_variables: [],
		value_help: [],
		degraded_steps: [],
		license: null,
		favorite: false,
		version: 3,
		created_at: "2026-12-01T00:00:00Z",
		updated_at: "2026-12-01T00:00:00Z",
		...over,
	};
}

const GAME = {
	id: "g1",
	name: "Minecraft",
	source_kind: "manual",
	steam_app_id: null,
	latest_version: "100",
	header_image: { url: null, source: null, custom_type: null },
} as Game;

function activity(over: Partial<Activity> = {}): Activity {
	return {
		id: "a1",
		kind: "server_install",
		host_id: "h1",
		server_id: "s1",
		state: "running",
		attempt: 1,
		max_attempts: 3,
		phase: "downloading",
		percent: 40,
		message: "Fetching files",
		error_code: null,
		actor_id: "u1",
		target_id: null,
		cancelable: true,
		completed_after_expiry: false,
		created_at: "2026-12-19T10:00:00Z",
		started_at: null,
		finished_at: null,
		updated_at: "2026-12-19T10:00:00Z",
		...over,
	} as Activity;
}

function stub(current: Server, extra: { activities?: Activity[] } = {}) {
	vi.spyOn(serversApi, "get").mockResolvedValue(current);
	vi.spyOn(serversApi, "game").mockResolvedValue(GAME);
	vi.spyOn(serversApi, "permissions").mockRejectedValue(new ApiError(500, "internal", "unavailable", "r1"));
	vi.spyOn(serversApi, "effectiveConfig").mockResolvedValue({
		server_id: "s1",
		game_id: "g1",
		shared_profile_id: null,
		resolved: { resources: [], launch: [] },
		issues: [],
		warnings: [],
		update_needed: false,
		applies_at_start: false,
	} as EffectiveConfig);
	vi.spyOn(serversApi, "activity").mockResolvedValue({ items: extra.activities ?? [], total: 0, page: 1, per_page: 50 } as never);
	vi.spyOn(hostsApi, "get").mockResolvedValue({
		id: "h1",
		name: "Box",
		status: "online",
		os: "linux",
		inventory: { nics: [{ name: "eth0", addresses: ["127.0.0.1", "10.0.0.5"] }] },
	} as never);
	vi.spyOn(backupsApi, "list").mockResolvedValue([]);
}

function page(tab: ServerTab = "overview", onTabChange: (tab: ServerTab) => void = () => undefined, viewer: Viewer = ADMIN) {
	return <ServerDetailPage serverId="s1" tab={tab} onTabChange={onTabChange} viewer={viewer} onGone={() => undefined} />;
}

afterEach(() => {
	topics.clear();
	vi.restoreAllMocks();
});

describe("helpers", () => {
	it("picks the first public address and builds the Steam link", () => {
		expect(
			hostAddress({
				inventory: {
					nics: [
						{ name: "lo", addresses: ["127.0.0.1", "::1"] },
						{ name: "eth0", addresses: ["fe80::1", "fd00::2", "10.0.0.5"] },
					],
				},
			} as never),
		).toBe("10.0.0.5");
		expect(hostAddress(undefined)).toBeNull();
		expect(steamConnectUrl({ source_kind: "steam", steam_app_id: 1 }, "10.0.0.5", 27015)).toBe("steam://connect/10.0.0.5:27015");
		expect(steamConnectUrl({ source_kind: "manual", steam_app_id: null }, "10.0.0.5", 25565)).toBeNull();
	});

	it("reads degraded step keys from the state reason", () => {
		expect(degradedSteps("degraded: db, proxy")).toEqual(["db", "proxy"]);
		expect(degradedSteps("crash")).toEqual([]);
		expect(degradedSteps(null)).toEqual([]);
	});

	it("lists console steps only for several applicable steps and marks the primary", () => {
		const resolved = {
			resources: [],
			launch: [
				{ step: { key: "game", priority: 10, args: [], executable: "a" } },
				{ step: { key: "db", priority: 1, args: [], executable: "b" } },
				{ step: { key: "win-only", os: "windows", priority: 5, args: [], executable: "c" } },
			],
		} as unknown as Resolved;
		expect(consoleSteps(resolved, "linux")).toEqual([
			{ key: "db", label: "db", primary: false },
			{ key: "game", label: "game (main)", primary: true },
		]);
		expect(consoleSteps({ resources: [], launch: [resolved.launch[0] as never] }, "linux")).toEqual([]);
	});

	it("builds file paths and picks an editor language", () => {
		expect(joinPath("", "a.txt")).toBe("a.txt");
		expect(joinPath("cfg", "a.txt")).toBe("cfg/a.txt");
		expect(parentOf("cfg/sub")).toBe("cfg");
		expect(parentOf("cfg")).toBe("");
		expect(languageOf("server.properties")).toBe("ini");
		expect(languageOf("a/b.JSON")).toBe("json");
		expect(languageOf("run.sh")).toBe("text");
	});

	it("marks patched rows as the server's own override and resettable", () => {
		const rows = configRows();
		expect(rows.find((row) => row.key === "motd")).toMatchObject({ value: "patched", provenance: "server_override", resettable: true });
		expect(rows.find((row) => row.key === "difficulty")).toMatchObject({ provenance: "game_default", resettable: false });
	});
});

describe("ServerDetailPage", () => {
	it("lists the files again after a change, not after its own lookup", async () => {
		stub(server());
		const list = vi.spyOn(filesApi, "list").mockResolvedValue({ entries: [], truncated: false } as never);
		await renderWithApp(page("files"));
		await waitFor(() => expect(list).toHaveBeenCalledTimes(1));
		const finish = (kind: string) =>
			act(async () => topics.get("server:s1")?.({ type: "activity", activity: activity({ kind, state: "succeeded" }) } as never, 1));

		await finish("file_list");
		expect(list).toHaveBeenCalledTimes(1);
		await finish("backup_restore");
		await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
	});

	it("starts a stopped server and shows the transitional and running states from the topic", async () => {
		const user = userEvent.setup();
		stub(server());
		const act_ = vi.spyOn(serversApi, "act").mockResolvedValue();
		const { container } = await renderWithApp(page());
		expect(await screen.findByRole("heading", { name: "Alpha" })).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Start" }));
		expect(act_).toHaveBeenCalledWith("s1", "start");

		act(() =>
			topics.get("server:s1")?.({ type: "server_state", state: "starting", desired_state: "running", deleting: false, removed: false, at: "x" }, 1),
		);
		expect(await screen.findByText("Starting")).toBeInTheDocument();
		expect(screen.getByText(/this page updates by itself/)).toBeInTheDocument();
		act(() => topics.get("server:s1")?.({ type: "server_state", state: "running", desired_state: "running", deleting: false, removed: false, at: "y" }, 2));
		expect(await screen.findByText("Running")).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
		expect(screen.getByRole("button", { name: "Restart" })).toBeEnabled();
		expect(await axeViolations(container)).toEqual([]);
	});

	// The newest version of the game, 100, can be for another system than that of the host.
	it("offers no update while the host has no newer version to get", async () => {
		stub(server({ build_version: "90", available_version: "90" }));
		await renderWithApp(page());
		expect(await screen.findByRole("button", { name: "Start" })).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Update available" })).toBeNull();
	});

	it("offers the version that an update installs on the host", async () => {
		stub(server({ build_version: "90", available_version: "95" }));
		await renderWithApp(page());
		await userEvent.click(await screen.findByRole("button", { name: "Update available" }));
		expect(await screen.findByText(/Installed 90, newest 95/)).toBeInTheDocument();
	});

	it("confirms a kill and says it cannot be canceled", async () => {
		const user = userEvent.setup();
		stub(server({ actual_state: "running" }));
		const act_ = vi.spyOn(serversApi, "act").mockResolvedValue();
		await renderWithApp(page());
		await user.click(await screen.findByRole("button", { name: "More server actions" }));
		await user.click(await screen.findByRole("menuitem", { name: /Kill process/ }));
		expect(await screen.findByText(/cannot be canceled/)).toBeInTheDocument();
		expect(act_).not.toHaveBeenCalled();
		await user.click(screen.getByRole("button", { name: "Kill" }));
		await waitFor(() => expect(act_).toHaveBeenCalledWith("s1", "kill"));
	});

	it("deletes only after the exact name is typed and keeps backups by default", async () => {
		const user = userEvent.setup();
		stub(server());
		vi.spyOn(backupsApi, "list").mockResolvedValue([{ id: "b1" }, { id: "b2" }] as never);
		const remove = vi.spyOn(serversApi, "remove").mockResolvedValue();
		await renderWithApp(page());
		await user.click(await screen.findByRole("button", { name: "More server actions" }));
		await user.click(await screen.findByRole("menuitem", { name: "Delete server" }));
		expect(await screen.findByLabelText("Also delete 2 backups")).not.toBeChecked();
		const action = screen.getByRole("button", { name: "Delete" });
		expect(action).toBeDisabled();
		await user.type(screen.getByLabelText("Type Alpha to confirm"), "Alph");
		expect(action).toBeDisabled();
		await user.type(screen.getByLabelText("Type Alpha to confirm"), "a");
		expect(action).toBeEnabled();
		await user.click(action);
		await waitFor(() => expect(remove).toHaveBeenCalledWith("s1", false));
	});

	it("offers no backup choice for a server without backups", async () => {
		const user = userEvent.setup();
		stub(server());
		await renderWithApp(page());
		await user.click(await screen.findByRole("button", { name: "More server actions" }));
		await user.click(await screen.findByRole("menuitem", { name: "Delete server" }));
		expect(await screen.findByText("This server has no backups.")).toBeInTheDocument();
		expect(screen.queryByRole("switch", { name: /Also delete/ })).not.toBeInTheDocument();
	});

	it("edits the limits, enables Save once something changed and saves against the read version", async () => {
		const user = userEvent.setup();
		stub(server());
		vi.spyOn(serversApi, "overrideDocument").mockResolvedValue({ schema_version: 1, resources: [], launch: [] });
		const patch = vi.spyOn(serversApi, "patch").mockResolvedValue(server({ max_players: 20, version: 4 }));
		await renderWithApp(page("config"));
		await user.click(await screen.findByRole("button", { name: "Edit" }));
		expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
		const limit = screen.getByLabelText("Player limit");
		await user.clear(limit);
		await user.type(limit, "20");
		expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Save" }));
		await waitFor(() => expect(patch).toHaveBeenCalledWith(expect.objectContaining({ id: "s1", version: 3 }), { max_players: 20 }));
	});

	it("blocks Save on a limit that is not a number", async () => {
		const user = userEvent.setup();
		stub(server());
		vi.spyOn(serversApi, "overrideDocument").mockResolvedValue({ schema_version: 1, resources: [], launch: [] });
		await renderWithApp(page("config"));
		await user.click(await screen.findByRole("button", { name: "Edit" }));
		await user.type(screen.getByLabelText("Minimum memory (MB)"), "lots");
		expect(await screen.findAllByText("Enter a whole number")).not.toHaveLength(0);
		expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
	});

	it("says which limits the game uses while they are empty", async () => {
		const fallback = (name: string, value: number) => ({ name, label: null, rule: null, required: false, default: value, help: "", url: "" });
		stub(server({ value_help: [fallback("max_players", 8), fallback("memory_min_mb", 1024), fallback("memory_max_mb", 4096)] }));
		await renderWithApp(page("config"));
		expect(await screen.findByLabelText("Player limit")).toHaveAccessibleDescription("Empty for 8");
		expect(screen.getByLabelText("Minimum memory (MB)")).toHaveAccessibleDescription("Empty for 1024");
		expect(screen.getByLabelText("Maximum memory (MB)")).toHaveAccessibleDescription("Empty for 4096");
	});

	it("never offers a password value, only set-state and a replace field", async () => {
		stub(server());
		await renderWithApp(page("config"));
		expect(await screen.findByText("Set. Enter a new value to replace it.")).toBeInTheDocument();
		expect(screen.getByLabelText("Join password")).toHaveValue("");
	});

	it("shows a generated password on request and hides it again", async () => {
		const user = userEvent.setup();
		const value = "made-up-by-the-server";
		stub(server({ admin_password_set: true, generated_passwords: ["admin_password"] }));
		const reveal = vi.spyOn(serversApi, "revealSecret").mockResolvedValue(value);
		await renderWithApp(page("config"));
		await user.click(await screen.findByRole("button", { name: "Show" }));
		expect(await screen.findByText(value)).toBeInTheDocument();
		expect(reveal).toHaveBeenCalledWith("s1", "admin_password");
		await user.click(screen.getByRole("button", { name: "Hide" }));
		expect(screen.queryByText(value)).not.toBeInTheDocument();
	});

	it("asks for a token only when the game takes one, with the official page", async () => {
		stub(server());
		const { unmount } = await renderWithApp(page("config"));
		expect(await screen.findByLabelText("Admin password")).toBeInTheDocument();
		expect(screen.queryByLabelText("Game token")).not.toBeInTheDocument();
		unmount();
		stub(
			server({
				missing_values: ["game_token"],
				missing_variables: [{ name: "address", label: "Host address" }],
				value_help: [
					{
						name: "game_token",
						label: "Player ID",
						rule: null,
						required: true,
						default: null,
						help: "Create one per server",
						url: "https://example.com/tokens",
					},
				],
			}),
		);
		await renderWithApp(page("config"));
		expect(await screen.findByLabelText("Player ID")).toBeInTheDocument();
		expect(screen.getByText(/does not start without Player ID and Host address/)).toBeInTheDocument();
		expect(screen.getByText(/Create one per server/)).toBeInTheDocument();
		expect(screen.getByRole("link", { name: /example.com/ })).toHaveAttribute("href", "https://example.com/tokens");
		expect(screen.queryByRole("button", { name: "Generate and save" })).not.toBeInTheDocument();
	});

	it("checks a new name and password against the rule of the game while they are typed", async () => {
		const user = userEvent.setup();
		const about = { label: null, required: false, default: null, help: null, url: null };
		const rule = { max_length: null, letters_digits_and: null, without: ";", text: "none of ;" };
		const old = "Old; name";
		stub(
			server({
				name: old,
				value_help: [
					{ ...about, name: "server_name", rule },
					{ ...about, name: "password", rule },
				],
			}),
		);
		await renderWithApp(page("config"));
		await user.click(await screen.findByRole("button", { name: "Edit" }));
		const name = screen.getByLabelText("Name");
		expect(name).toBeValid();
		await user.type(name, "r");
		expect(name).toHaveAccessibleDescription("The game takes none of ;");
		await user.type(screen.getByLabelText("Join password"), "a;b");
		expect(screen.getByRole("button", { name: "Save join password" })).toBeDisabled();
	});

	it("says which value the game needs and generates a password only when asked", async () => {
		const user = userEvent.setup();
		stub(server({ missing_values: ["admin_password"] }));
		const generate = vi.spyOn(serversApi, "generateSecret").mockResolvedValue();
		await renderWithApp(page("config"));
		expect(await screen.findByText(/does not start without an admin password/)).toBeInTheDocument();
		expect(generate).not.toHaveBeenCalled();
		await user.click(screen.getByRole("button", { name: "Generate and save" }));
		expect(generate).toHaveBeenCalledWith("s1", "admin_password");
	});

	it("asks for the license of the game and accepts it only when told to", async () => {
		const user = userEvent.setup();
		const license = { url: "https://example.test/eula" };
		stub(server({ license, eula_accepted_at: "2026-12-01T00:00:00Z" }));
		const { unmount } = await renderWithApp(page("config"));
		expect(await screen.findByLabelText("Admin password")).toBeInTheDocument();
		expect(screen.queryByText(/Nobody accepted the license/)).not.toBeInTheDocument();
		unmount();
		stub(server({ license }));
		const patch = vi.spyOn(serversApi, "patch").mockResolvedValue(server({ license }));
		await renderWithApp(page("config"));
		expect(await screen.findByText(/Nobody accepted the license agreement of Minecraft/)).toBeInTheDocument();
		expect(screen.getByRole("link", { name: /Read the license agreement/ })).toHaveAttribute("href", "https://example.test/eula");
		expect(patch).not.toHaveBeenCalled();
		await user.click(screen.getByRole("button", { name: "I accept the license agreement" }));
		expect(patch).toHaveBeenCalledWith(expect.objectContaining({ id: "s1" }), { eula_accepted: true });
	});

	it("opens the tab named in the URL and reports tab changes", async () => {
		const user = userEvent.setup();
		stub(server(), { activities: [activity()] });
		const change = vi.fn();
		await renderWithApp(page("activity", change));
		expect(await screen.findByRole("progressbar", { name: "Server install progress" })).toHaveAttribute("value", "40");
		expect(screen.getByRole("tab", { name: "Activity" })).toHaveAttribute("aria-selected", "true");
		await user.click(screen.getByRole("tab", { name: "Overview" }));
		expect(change).toHaveBeenCalledWith("overview");
	});

	it("offers cancel only for activities the server says can be canceled", async () => {
		stub(server(), { activities: [activity({ id: "a1", cancelable: true }), activity({ id: "a2", kind: "server_kill", cancelable: false })] });
		await renderWithApp(page("activity"));
		expect(await screen.findByRole("button", { name: "Cancel Server install" })).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Cancel Server kill" })).not.toBeInTheDocument();
	});

	it("asks for a Steam Guard code while an install waits for one and relays it", async () => {
		const user = userEvent.setup();
		stub(server(), { activities: [activity({ id: "a1", phase: "awaiting_steam_guard" })] });
		const send = vi.spyOn(serversApi, "sendSteamGuardCode").mockResolvedValue();
		await renderWithApp(page("activity"));
		const field = await screen.findByLabelText("Steam Guard code");
		await user.type(field, "ab 12");
		expect(screen.getByRole("button", { name: "Send code" })).toBeDisabled();
		await user.clear(field);
		await user.type(field, "AB12C");
		await user.click(screen.getByRole("button", { name: "Send code" }));
		await waitFor(() => expect(send).toHaveBeenCalledWith("a1", "AB12C"));
	});

	it("shows why a Steam Guard code was refused and offers no prompt for other phases", async () => {
		const user = userEvent.setup();
		stub(server(), { activities: [activity({ id: "a1", phase: "awaiting_steam_guard" }), activity({ id: "a2", phase: "downloading" })] });
		vi.spyOn(serversApi, "sendSteamGuardCode").mockRejectedValue(
			new ApiError(403, "steam_guard_forbidden", "Only the person who started this can send the code", "r1"),
		);
		await renderWithApp(page("activity"));
		expect(await screen.findAllByLabelText("Steam Guard code")).toHaveLength(1);
		await user.type(screen.getByLabelText("Steam Guard code"), "123456");
		await user.click(screen.getByRole("button", { name: "Send code" }));
		expect(await screen.findByText("Only the person who started this can send the code")).toBeInTheDocument();
	});

	it("warns that mods run with the game's privileges", async () => {
		stub(server());
		vi.spyOn(await import("./api").then((module) => module.modsApi), "list").mockResolvedValue([]);
		await renderWithApp(page("mods"));
		expect(await screen.findByText(/same rights as the game/)).toBeInTheDocument();
	});

	it("shows a not-found message for a server the caller cannot see", async () => {
		vi.spyOn(serversApi, "get").mockRejectedValue(new ApiError(404, "not_found", "no such server", "r1"));
		await renderWithApp(page());
		expect(await screen.findByText("This server does not exist or you cannot see it.")).toBeInTheDocument();
	});

	it("renders only the controls the permission summary allows", async () => {
		stub(server());
		vi.spyOn(serversApi, "permissions").mockResolvedValue({ owner: false, admin: false, verbs: ["server.view", "server.start"] });
		await renderWithApp(page("overview", () => undefined, { userId: "u9", admin: false, verbs: [] }));
		expect(await screen.findByRole("button", { name: "Start" })).toBeEnabled();
		expect(screen.queryByRole("button", { name: "Edit" })).not.toBeInTheDocument();
		expect(screen.queryByRole("tab", { name: "Permissions" })).not.toBeInTheDocument();
		expect(screen.queryByRole("tab", { name: "Console" })).not.toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "More server actions" }));
		expect(await screen.findByRole("menuitem", { name: "Add to favorites" })).toBeInTheDocument();
		expect(screen.queryByRole("menuitem", { name: "Delete server" })).not.toBeInTheDocument();
		expect(screen.queryByRole("menuitem", { name: "Transfer ownership" })).not.toBeInTheDocument();
	});

	it("offers nothing the session does not prove while the summary loads", async () => {
		stub(server());
		vi.spyOn(serversApi, "permissions").mockReturnValue(new Promise(() => undefined));
		await renderWithApp(page("overview", () => undefined, { userId: "u9", admin: false, verbs: [] }));
		await screen.findByRole("heading", { name: "Alpha" }).catch(() => undefined);
		expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
	});

	it("lists the degraded steps the server stored", async () => {
		stub(server({ actual_state: "running", degraded_steps: ["db", "proxy"] }));
		await renderWithApp(page());
		expect(await screen.findByText(/Degraded: db, proxy is not running/)).toBeInTheDocument();
	});

	it("disables a control after the server answered 403 for it", async () => {
		const user = userEvent.setup();
		stub(server());
		vi.spyOn(serversApi, "act").mockRejectedValue(new ApiError(403, "forbidden", "no", "r1"));
		await renderWithApp(page("overview", () => undefined, { userId: "u9", admin: false, verbs: [] }));
		await user.click(await screen.findByRole("button", { name: "Start" }));
		await waitFor(() => expect(screen.getByRole("button", { name: "Start" })).toBeDisabled());
	});
});

describe("serversSearchSchema", () => {
	it("takes the state pairs the dashboard links to and drops anything else", () => {
		expect(serversSearchSchema.parse({ state: "crashed,failed" }).state).toBe("crashed,failed");
		expect(serversSearchSchema.parse({ state: "installing,updating" }).state).toBe("installing,updating");
		expect(serversSearchSchema.parse({ state: "running,stopped" }).state).toBeUndefined();
	});
});
