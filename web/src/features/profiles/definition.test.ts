import { type ConfigRow, DefinitionEdit, itemRowOfLocation, type LaunchStep, parseIssue, parseIssues } from "./definition";

const STEPS: LaunchStep[] = [
	{ key: "web", os: "linux", executable: "web.sh", args: [], priority: 1 },
	{ key: "db", os: "linux", executable: "db.sh", args: [], priority: 0 },
	{ key: "game", os: "linux", executable: "game.sh", args: [], priority: 1 },
];

describe("DefinitionEdit launch order", () => {
	it("starts by priority and keeps declaration order for equal priorities", () => {
		expect(DefinitionEdit.startOrder(STEPS).map((step) => step.key)).toEqual(["db", "web", "game"]);
	});

	it("numbers the priorities by position after a move and allows several steps for one OS", () => {
		const keys = DefinitionEdit.move(["db", "web", "game"], 2, 0);
		expect(keys).toEqual(["game", "db", "web"]);
		const arranged = DefinitionEdit.arrangeSteps(STEPS, keys);
		expect(arranged.map((step) => [step.key, step.priority])).toEqual([
			["game", 0],
			["db", 1],
			["web", 2],
		]);
		expect(arranged.every((step) => step.os === "linux")).toBe(true);
	});

	it("ignores moves outside the list", () => {
		expect(DefinitionEdit.move(["a", "b"], 0, 5)).toEqual(["a", "b"]);
	});
});

describe("DefinitionEdit overlay values", () => {
	const row: ConfigRow = {
		id: DefinitionEdit.rowId("server.properties", { key: "motd" }),
		resourceKey: "server.properties",
		resourcePath: "server.properties",
		path: "",
		category: "",
		key: "motd",
		label: "Message",
		value: "hello",
		provenance: "game_default",
		resettable: false,
	};

	it("records a patch and drops it again on reset", () => {
		const set = DefinitionEdit.setOverlayValue(DefinitionEdit.emptyOverlay(), row, "hi");
		expect(set.resources).toEqual([{ key: "server.properties", items: [{ key: "motd", value: "hi" }] }]);
		const again = DefinitionEdit.setOverlayValue(set, row, "hey");
		expect(again.resources[0]?.items).toHaveLength(1);
		expect(DefinitionEdit.resetOverlayValue(again, row).resources).toEqual([]);
	});

	it("lays unsaved patches over resolved rows and marks them as shared", () => {
		const resolved = {
			resources: [
				{
					key: "server.properties",
					kind: "config_file",
					content: "ini",
					provenance: "game_default" as const,
					items: [{ item: { key: "motd", value: "hello" }, provenance: "game_default" as const }],
				},
			],
			launch: [],
		};
		const overlay = DefinitionEdit.setOverlayValue(DefinitionEdit.emptyOverlay(), row, "hi");
		const [shown] = DefinitionEdit.rowsOfResolved(resolved, overlay);
		expect(shown).toMatchObject({ value: "hi", provenance: "shared_profile", resettable: true });
	});
});

describe("server issue mapping", () => {
	it("reads the location and text of a validation message", () => {
		expect(parseIssue("1 validation issue(s); first: resources[1].items[0].value: unknown placeholder")).toEqual({
			location: "resources[1].items[0].value",
			text: "unknown placeholder",
		});
		expect(parseIssue("something else entirely")).toBeNull();
	});

	it("finds the row of an item location", () => {
		const definition = DefinitionEdit.asDefinition({ resources: [{ key: "a", kind: "config_file", content: "ini", items: [{ key: "x", value: "1" }] }] });
		expect(itemRowOfLocation("resources[0].items[0].value", definition)).toBe(DefinitionEdit.rowId("a", { key: "x" }));
		expect(itemRowOfLocation("resources[3].items[0].value", definition)).toBeNull();
	});
});

describe("DefinitionEdit stop", () => {
	const inherited = { method: "stdin" as const, command: "/stop", before: ["/save"], wait_secs: 5, graceful_timeout_secs: 90 };

	it("drops what the chosen method does not take", () => {
		expect(DefinitionEdit.changeStop(inherited, { method: "signal" })).toEqual({ method: "signal", graceful_timeout_secs: 90 });
		expect(DefinitionEdit.changeStop({ method: "rcon", command: "quit", signal: "sigint" }, { method: "stdin" })).toEqual({
			method: "stdin",
			command: "quit",
		});
	});

	it("starts an overlay from the inherited method and keeps its own time limit", () => {
		const limited = DefinitionEdit.setOverlayStopTimeout(DefinitionEdit.emptyOverlay(), 30);
		expect(limited.stop).toEqual({ graceful_timeout_secs: 30 });
		const changed = DefinitionEdit.setOverlayStop(limited, inherited, { command: "/quit" });
		expect(changed.stop).toEqual({ method: "stdin", command: "/quit", before: ["/save"], wait_secs: 5, graceful_timeout_secs: 30 });
		const reset = DefinitionEdit.resetOverlayStopMethod(changed);
		expect(reset.stop).toEqual({ graceful_timeout_secs: 30 });
		expect(DefinitionEdit.setOverlayStopTimeout(reset, undefined)).not.toHaveProperty("stop");
	});
});

describe("DefinitionEdit per-system texts", () => {
	it("removes an emptied system and then the field, keeping the rest of the document", () => {
		const definition = DefinitionEdit.asDefinition({ mods: { kept: true } });
		const set = DefinitionEdit.setPerSystem(definition, "steam_branch", "linux", "beta");
		expect(set.steam_branch).toEqual({ linux: "beta" });
		expect(DefinitionEdit.setPerSystem(set, "steam_branch", "linux", "")).toEqual(definition);
	});
});

describe("server issue lists", () => {
	it("splits a summary into its locations and reads a parse error", () => {
		expect(parseIssues("2 validation issue(s): stop.command: the stop command is empty; profile_folder.linux: use `/`")).toEqual([
			{ location: "stop.command", text: "the stop command is empty" },
			{ location: "profile_folder.linux", text: "use `/`" },
		]);
		expect(parseIssues("invalid definition at stop.graceful_timeout_secs: invalid value")).toEqual([
			{ location: "stop.graceful_timeout_secs", text: "invalid value" },
		]);
	});
});
