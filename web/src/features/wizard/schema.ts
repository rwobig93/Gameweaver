import { z } from "zod";
import { VARIABLE_RULE, VARIABLE_VALUE } from "@/features/profiles/definition";
import { textRuleIssue } from "@/features/servers/textRule";
import type { CreateOptions, PasswordName, PasswordOption, PortRole, SettingOption, VariableOption } from "./api";

/** Limits the server enforces; the wizard mirrors them so errors show before the request. */
export const NAME_MAX = 64;
export const PASSWORD_MAX = 128;
const TOKEN_MAX = 1024;
export const MIN_PORT = 1024;
export const MAX_PORT = 65535;

export const STEPS = ["game", "host", "settings", "access", "review"] as const;
export type StepId = (typeof STEPS)[number];

export const STEP_LABELS: Record<StepId, string> = {
	game: "Game",
	host: "Host",
	settings: "Profile and settings",
	access: "Credentials and ports",
	review: "Review",
};

export const PORT_ROLES: readonly PortRole[] = ["game", "peer", "query", "rcon"];

const CONTROL = /\p{Cc}/u;

/** Everything the user enters; the three passwords are the only values that never reach storage. */
export interface WizardValues {
	gameId: string;
	hostId: string;
	sharedProfileId: string;
	name: string;
	isPrivate: boolean;
	eulaAccepted: boolean;
	maxPlayers: string;
	memoryMinMb: string;
	memoryMaxMb: string;
	portMode: "auto" | "manual";
	ports: Record<PortRole, string>;
	password: string;
	adminPassword: string;
	rconPassword: string;
	gameToken: string;
	/** Named values of the game; not secret. */
	variables: Record<string, string>;
}

/** The fields that are never stored in the browser. */
export type PasswordKey = "password" | "adminPassword" | "rconPassword" | "gameToken";

export type PersistedValues = Omit<WizardValues, PasswordKey>;

export const EMPTY_VALUES: WizardValues = {
	gameId: "",
	hostId: "",
	sharedProfileId: "",
	name: "",
	isPrivate: false,
	eulaAccepted: false,
	maxPlayers: "",
	memoryMinMb: "",
	memoryMaxMb: "",
	portMode: "auto",
	ports: { game: "", peer: "", query: "", rcon: "" },
	password: "",
	adminPassword: "",
	rconPassword: "",
	gameToken: "",
	variables: {},
};

/** What a step needs besides the values: the server's description of the game and host. */
export interface StepContext {
	settings: readonly SettingOption[];
	/** Passwords the game says something about, and its token when it takes one. */
	passwords: readonly PasswordOption[];
	/** What the game says about the name of a server. */
	name: CreateOptions["name"];
	/** Named values the game cannot start without. */
	variables: readonly VariableOption[];
	/** Roles the chosen host would allocate; manual ports are asked for these. */
	portRoles: readonly PortRole[];
	eulaRequired: boolean;
	/** Ids of hosts a server can be created on. */
	eligibleHosts: ReadonlySet<string>;
}

const secretRule = z
	.string()
	.refine((value) => !CONTROL.test(value), "Must not contain control characters")
	.refine((value) => !/^[-@]/.test(value), "Must not start with - or @");
const passwordRule = secretRule.max(PASSWORD_MAX, `At most ${PASSWORD_MAX} characters`);
const tokenRule = secretRule.max(TOKEN_MAX, `At most ${TOKEN_MAX} characters`).refine((value) => !/\s/.test(value), "Must not contain spaces");

/** Zod schema of the issues of one step; paths name the `WizardValues` field. */
export function stepSchema(step: StepId, context: StepContext): z.ZodType<WizardValues> {
	const base = z.custom<WizardValues>();
	switch (step) {
		case "game":
			return base.superRefine((values, ctx) => {
				if (!values.gameId) {
					ctx.addIssue({ code: "custom", path: ["gameId"], message: "Choose a game" });
				}
			});
		case "host":
			return base.superRefine((values, ctx) => {
				if (!values.hostId) {
					ctx.addIssue({ code: "custom", path: ["hostId"], message: "Choose a host" });
				} else if (!context.eligibleHosts.has(values.hostId)) {
					ctx.addIssue({ code: "custom", path: ["hostId"], message: "Choose a host that can run this game" });
				}
			});
		case "settings":
			return base.superRefine((values, ctx) => {
				for (const setting of context.settings) {
					const key = settingKey(setting.name);
					const message = numberIssue(values[key], setting);
					if (message) {
						ctx.addIssue({ code: "custom", path: [key], message });
					}
				}
				for (const variable of context.variables) {
					const value = (values.variables[variable.name] ?? "").trim();
					const message = value === "" ? "The game does not start without it" : VARIABLE_VALUE.test(value) ? null : VARIABLE_RULE;
					if (message) {
						ctx.addIssue({ code: "custom", path: ["variables", variable.name], message });
					}
				}
				const min = Number(values.memoryMinMb);
				const max = Number(values.memoryMaxMb);
				if (values.memoryMinMb && values.memoryMaxMb && Number.isFinite(min) && Number.isFinite(max) && min > max) {
					ctx.addIssue({ code: "custom", path: ["memoryMinMb"], message: "Initial memory must not exceed the memory limit" });
				}
			});
		case "access":
			return base.superRefine((values, ctx) => {
				const name = values.name.trim();
				if (!name) {
					ctx.addIssue({ code: "custom", path: ["name"], message: "Enter a name" });
				} else if (name.length > NAME_MAX) {
					ctx.addIssue({ code: "custom", path: ["name"], message: `At most ${NAME_MAX} characters` });
				} else if (CONTROL.test(name)) {
					ctx.addIssue({ code: "custom", path: ["name"], message: "Must not contain control characters" });
				} else {
					const message = textRuleIssue(context.name?.rule, name);
					if (message) {
						ctx.addIssue({ code: "custom", path: ["name"], message });
					}
				}
				for (const needed of context.passwords) {
					const field = passwordKey(needed.kind);
					if (needed.required && !needed.generated && !values[field]) {
						ctx.addIssue({ code: "custom", path: [field], message: "The game does not start without it" });
					}
					const message = values[field] ? textRuleIssue(needed.rule, values[field]) : null;
					if (message) {
						ctx.addIssue({ code: "custom", path: [field], message });
					}
				}
				for (const field of ["password", "adminPassword", "rconPassword", "gameToken"] as const) {
					const parsed = (field === "gameToken" ? tokenRule : passwordRule).safeParse(values[field]);
					if (values[field] && !parsed.success) {
						ctx.addIssue({ code: "custom", path: [field], message: parsed.error.issues[0]?.message ?? "Not allowed" });
					}
				}
				if (values.portMode === "manual") {
					const seen = new Set<number>();
					for (const role of context.portRoles) {
						const message = portIssue(values.ports[role]);
						if (message) {
							ctx.addIssue({ code: "custom", path: ["ports", role], message });
						} else if (seen.has(Number(values.ports[role]))) {
							ctx.addIssue({ code: "custom", path: ["ports", role], message: "Two roles cannot share a port" });
						}
						seen.add(Number(values.ports[role]));
					}
				}
			});
		case "review":
			return base.superRefine((values, ctx) => {
				if (context.eulaRequired && !values.eulaAccepted) {
					ctx.addIssue({ code: "custom", path: ["eulaAccepted"], message: "Accept the end user license agreement to create this server" });
				}
			});
	}
}

/** The values field that holds a setting. */
export function settingKey(name: SettingOption["name"]): "maxPlayers" | "memoryMinMb" | "memoryMaxMb" {
	switch (name) {
		case "max_players":
			return "maxPlayers";
		case "memory_min_mb":
			return "memoryMinMb";
		case "memory_max_mb":
			return "memoryMaxMb";
	}
}

/** The values field that holds a password. */
export function passwordKey(name: PasswordName): PasswordKey {
	switch (name) {
		case "password":
			return "password";
		case "admin_password":
			return "adminPassword";
		case "rcon_password":
			return "rconPassword";
		case "game_token":
			return "gameToken";
	}
}

function numberIssue(text: string, setting: SettingOption): string | null {
	if (!text.trim()) {
		return setting.required ? `Enter ${setting.label.toLowerCase()}` : null;
	}
	const value = Number(text);
	if (!Number.isInteger(value)) {
		return "Enter a whole number";
	}
	if (value < setting.min || value > setting.max) {
		return `Between ${setting.min} and ${setting.max}`;
	}
	return null;
}

function portIssue(text: string): string | null {
	if (!text.trim()) {
		return "Enter a port";
	}
	const value = Number(text);
	if (!Number.isInteger(value) || value < MIN_PORT || value > MAX_PORT) {
		return `A port between ${MIN_PORT} and ${MAX_PORT}`;
	}
	return null;
}

export type FieldErrors = Partial<Record<string, string>>;

/** Issues of `step` keyed by field; port issues are keyed `ports.<role>`. */
export function validateStep(step: StepId, values: WizardValues, context: StepContext): FieldErrors {
	const result = stepSchema(step, context).safeParse(values);
	const errors: FieldErrors = {};
	if (!result.success) {
		for (const issue of result.error.issues) {
			const key = issue.path.join(".");
			errors[key] ??= issue.message;
		}
	}
	return errors;
}

/** The step a field belongs to, for error summaries and edit links. */
export function stepOfField(field: string): StepId {
	if (field === "gameId") return "game";
	if (field === "hostId") return "host";
	if (field === "sharedProfileId" || field === "maxPlayers" || field.startsWith("memory") || field.startsWith("variables.")) return "settings";
	if (field === "eulaAccepted") return "review";
	return "access";
}

/** Shape of what `sessionStorage` may hold; anything else is dropped. */
export const persistedSchema = z.object({
	step: z.enum(STEPS),
	values: z.object({
		gameId: z.string().max(64),
		hostId: z.string().max(64),
		sharedProfileId: z.string().max(64),
		name: z.string().max(NAME_MAX * 2),
		isPrivate: z.boolean(),
		eulaAccepted: z.boolean(),
		maxPlayers: z.string().max(12),
		memoryMinMb: z.string().max(12),
		memoryMaxMb: z.string().max(12),
		portMode: z.enum(["auto", "manual"]),
		variables: z.record(z.string().max(32), z.string().max(128)).default({}),
		ports: z.object({ game: z.string().max(6), peer: z.string().max(6), query: z.string().max(6), rcon: z.string().max(6) }),
	}),
});

export type Persisted = z.infer<typeof persistedSchema>;
