import { describe, expect, it } from "vitest";
import type { SettingOption } from "./api";
import { EMPTY_VALUES, persistedSchema, type StepContext, validateStep, type WizardValues } from "./schema";

const MAX_PLAYERS: SettingOption = {
	name: "max_players",
	label: "Max players",
	unit: null,
	min: 1,
	max: 100,
	default: 20,
	game_default: null,
	required: true,
	advanced: false,
};

function context(overrides: Partial<StepContext> = {}): StepContext {
	return {
		settings: [],
		passwords: [],
		name: null,
		variables: [],
		portRoles: ["game", "query"],
		eulaRequired: false,
		eligibleHosts: new Set(["h1"]),
		...overrides,
	};
}

function values(overrides: Partial<WizardValues> = {}): WizardValues {
	return { ...EMPTY_VALUES, ...overrides };
}

describe("validateStep", () => {
	it("asks for a game and an eligible host", () => {
		expect(validateStep("game", values(), context())).toHaveProperty("gameId");
		expect(validateStep("host", values(), context())).toHaveProperty("hostId");
		expect(validateStep("host", values({ hostId: "h2" }), context())).toHaveProperty("hostId");
		expect(validateStep("host", values({ hostId: "h1" }), context())).toEqual({});
	});

	it("checks settings against the server's ranges", () => {
		const ctx = context({ settings: [MAX_PLAYERS] });
		expect(validateStep("settings", values(), ctx)).toHaveProperty("maxPlayers");
		expect(validateStep("settings", values({ maxPlayers: "0" }), ctx)).toHaveProperty("maxPlayers");
		expect(validateStep("settings", values({ maxPlayers: "2.5" }), ctx)).toHaveProperty("maxPlayers");
		expect(validateStep("settings", values({ maxPlayers: "16" }), ctx)).toEqual({});
	});

	it("rejects initial memory above the limit", () => {
		const errors = validateStep("settings", values({ memoryMinMb: "4096", memoryMaxMb: "2048" }), context());
		expect(errors).toHaveProperty("memoryMinMb");
	});

	it("mirrors the server rules for names and passwords", () => {
		expect(validateStep("access", values({ name: "  " }), context())).toHaveProperty("name");
		expect(validateStep("access", values({ name: "x".repeat(65) }), context())).toHaveProperty("name");
		expect(validateStep("access", values({ name: "Fine" }), context())).toEqual({});
		for (const bad of ["-lead", "@lead", "a\u0007b", "x".repeat(129)]) {
			expect(validateStep("access", values({ name: "Fine", password: bad }), context())).toHaveProperty("password");
		}
		expect(validateStep("access", values({ name: "Fine", password: "ok-pass" }), context())).toEqual({});
	});

	it("asks for a password the game needs unless the server makes one up", () => {
		const needs = (generated: boolean) =>
			context({ passwords: [{ kind: "admin_password", label: null, rule: null, required: true, generated, help: null, url: null }] });
		expect(validateStep("access", values({ name: "Fine" }), needs(false))).toEqual({ adminPassword: "The game does not start without it" });
		expect(validateStep("access", values({ name: "Fine", adminPassword: "ok-pass" }), needs(false))).toEqual({});
		expect(validateStep("access", values({ name: "Fine" }), needs(true))).toEqual({});
	});

	it("follows the rules of the game for the name and passwords", () => {
		const rule = { max_length: 9, letters_digits_and: "", without: null, text: "the rule" };
		const option = { kind: "password", label: null, required: false, generated: false, help: null, url: null, rule } as const;
		const strict = context({ name: { help: null, url: null, rule }, passwords: [option] });
		expect(validateStep("access", values({ name: "Fine one", password: "a-b" }), strict)).toEqual({
			name: "The game takes the rule",
			password: "The game takes the rule",
		});
		expect(validateStep("access", values({ name: "Fine1" }), strict)).toEqual({});
	});

	it("asks for the named values the game needs", () => {
		const needs = context({ variables: [{ name: "address", label: "Host address", choices: [], help: null, url: null }] });
		const step = (address: string) => validateStep("settings", values({ variables: { address } }), needs);
		expect(step(" ")).toEqual({ "variables.address": "The game does not start without it" });
		expect(step("192.0.2.10")).toEqual({});
		for (const bad of ["a..b", "a  b", "-x", "a;b"]) {
			expect(step(bad)["variables.address"]).toMatch(/letters, digits/);
		}
	});

	it("validates manual ports only when they are manual", () => {
		const base = values({ name: "Fine", ports: { game: "80", peer: "", query: "27016", rcon: "" } });
		expect(validateStep("access", base, context())).toEqual({});
		const manual = validateStep("access", { ...base, portMode: "manual" }, context());
		expect(manual["ports.game"]).toBeDefined();
		const clash = validateStep("access", { ...base, portMode: "manual", ports: { ...base.ports, game: "27016" } }, context());
		expect(clash["ports.query"]).toBeDefined();
	});

	it("requires the license acceptance only when the game has one", () => {
		expect(validateStep("review", values(), context())).toEqual({});
		expect(validateStep("review", values(), context({ eulaRequired: true }))).toHaveProperty("eulaAccepted");
		expect(validateStep("review", values({ eulaAccepted: true }), context({ eulaRequired: true }))).toEqual({});
	});
});

describe("persistedSchema", () => {
	it("drops anything that is not a draft", () => {
		expect(persistedSchema.safeParse({ step: "nowhere", values: {} }).success).toBe(false);
		expect(persistedSchema.safeParse("text").success).toBe(false);
	});
});
