/** Editing-side shapes of game definitions and profile overlays; the server validates every document on save. */

export type Layer = "game_default" | "shared_profile" | "server_override";
export type OsName = "windows" | "linux";

export const RESOURCE_KINDS = [
	"mod_path_root",
	"config_path_root",
	"log_path_root",
	"log_file",
	"config_file",
	"script_file",
	"executable",
	"save_data",
	"save_path_root",
	"backup_path",
] as const;
export const CONTENT_TYPES = ["raw", "ini", "json", "xml", "ignore", "batch", "powershell", "shell", "binary", "deleted"] as const;
export const INTERPRETERS = ["java", "dotnet", "powershell", "bash", "cmd"] as const;

export interface ConfigItem {
	path?: string;
	category?: string;
	key?: string;
	value: string;
	duplicate_key?: boolean;
	friendly_name?: string | null;
	omit_when_empty?: boolean;
}

export interface Resource {
	key: string;
	kind: string;
	content: string;
	path_windows?: string | null;
	path_linux?: string | null;
	load_existing?: boolean;
	restart_required?: boolean;
	items: ConfigItem[];
}

export interface LaunchOption {
	key: string;
	args: string[];
	enabled?: boolean;
	friendly_name?: string | null;
	omit_when_empty?: boolean;
}

export interface LaunchStep {
	key: string;
	os?: OsName | null;
	executable: string;
	working_dir?: string | null;
	interpreter?: string | null;
	interpreter_args?: string[];
	args: string[];
	priority?: number;
	env?: Record<string, string>;
	options?: LaunchOption[];
	extra_args?: string[];
	/** How a step that is not the primary one is asked to stop. */
	stop?: Record<string, unknown>;
	/** The step makes a file before the first start and is no part of the running server. */
	first_start?: { creates: string; unless?: string; timeout_secs?: number };
}

export type StopMethod = "signal" | "stdin" | "rcon";
export type StopSignal = "sigterm" | "sigint";

/** How the server is stopped. A default profile holds the whole of it, an overlay only what it changes. */
export interface Stop {
	method?: StopMethod | undefined;
	command?: string | undefined;
	before?: string[] | undefined;
	wait_secs?: number | undefined;
	signal?: StopSignal | undefined;
	graceful_timeout_secs?: number | undefined;
}

/** One text per operating system. */
export interface PerSystem {
	windows?: string;
	linux?: string;
}

export interface Definition {
	schema_version: number;
	resources: Resource[];
	launch: LaunchStep[];
	stop?: Stop;
	profile_folder?: PerSystem;
	steam_branch?: PerSystem;
	[other: string]: unknown;
}

export interface ItemPatch {
	path?: string;
	category?: string;
	key?: string;
	remove?: boolean;
	value?: string;
	duplicate_key?: boolean;
	friendly_name?: string | null;
}

export interface ResourcePatch {
	key: string;
	remove?: boolean;
	path_windows?: string | null;
	path_linux?: string | null;
	define?: Omit<Resource, "key" | "items">;
	items: ItemPatch[];
}

export interface LaunchPatch {
	step: string;
	options?: Record<string, boolean>;
	extra_args?: string[];
}

export interface Overlay {
	schema_version: number;
	resources: ResourcePatch[];
	launch: LaunchPatch[];
	stop?: Stop;
	/** Chosen values of the variables the game declares. */
	variables?: Record<string, string>;
	[other: string]: unknown;
}

export interface ResolvedItem {
	item: ConfigItem;
	provenance: Layer;
}

export interface ResolvedResource extends Omit<Resource, "items"> {
	provenance: Layer;
	items: ResolvedItem[];
}

export interface ResolvedLaunchStep {
	step: LaunchStep;
	options: { key: string; provenance: Layer }[];
	extra_args_provenance: Layer;
}

/** What the value of a variable may look like; the server checks the same rule. */
export const VARIABLE_VALUE = /^(?!.*(?: {2}|\.\.))[A-Za-z0-9](?:[A-Za-z0-9_. -]{0,62}[A-Za-z0-9])?$/;
export const VARIABLE_RULE = "Up to 64 letters, digits, spaces, _ - and ., with a letter or digit at both ends";

/** A value the game lets the user choose, with the one in effect. */
export interface ResolvedVariable {
	spec: { label?: string; default?: string; required?: boolean; optional?: boolean; choices?: string[]; help?: string; url?: string };
	/** Empty while nobody chose a value the game needs, or for an optional one. */
	value: string;
	provenance: Layer;
}

/** A change of a layer that found nothing to apply to or hides something of a lower layer. */
export interface ResolveWarning {
	layer: Layer;
	code: string;
	target: string;
}

export interface Resolved {
	resources: ResolvedResource[];
	launch: ResolvedLaunchStep[];
	stop?: Stop;
	variables?: Record<string, ResolvedVariable>;
	warnings?: ResolveWarning[];
}

/** One editable setting as the Config tab shows it. */
export interface ConfigRow {
	id: string;
	resourceKey: string;
	resourcePath: string;
	path: string;
	category: string;
	key: string;
	label: string;
	value: string;
	provenance: Layer;
	/** The row's value comes from this profile's own layer and can be reset to the inherited one. */
	resettable: boolean;
	/** The item stays out of the file while a password or limit in it is not set. */
	omittedWhenEmpty?: boolean;
}

const SEPARATOR = "\u0000";

/** Pure helpers that produce edited copies of definitions and overlays. */
export const DefinitionEdit = {
	emptyOverlay(): Overlay {
		return { schema_version: 1, resources: [], launch: [] };
	},

	asDefinition(document: unknown): Definition {
		const source = (typeof document === "object" && document !== null ? document : {}) as Partial<Definition>;
		return { ...source, schema_version: source.schema_version ?? 1, resources: source.resources ?? [], launch: source.launch ?? [] };
	},

	asOverlay(document: unknown): Overlay {
		const source = (typeof document === "object" && document !== null ? document : {}) as Partial<Overlay>;
		return { ...source, schema_version: source.schema_version ?? 1, resources: source.resources ?? [], launch: source.launch ?? [] };
	},

	rowId(resourceKey: string, item: Pick<ConfigItem, "path" | "category" | "key">): string {
		return [resourceKey, item.path ?? "", item.category ?? "", item.key ?? ""].join(SEPARATOR);
	},

	/** Display name of an item: its friendly name, else the key, else the locator. */
	label(item: ConfigItem): string {
		return item.friendly_name?.trim() || item.key || item.path || "(unnamed)";
	},

	pathOf(resource: Pick<Resource, "path_linux" | "path_windows">): string {
		return resource.path_linux || resource.path_windows || "";
	},

	/** Rows of a default profile: every item of the definition. */
	rowsOfDefinition(definition: Definition): ConfigRow[] {
		return definition.resources.flatMap((resource) =>
			resource.items.map((item) => ({
				id: DefinitionEdit.rowId(resource.key, item),
				resourceKey: resource.key,
				resourcePath: DefinitionEdit.pathOf(resource),
				path: item.path ?? "",
				category: item.category ?? "",
				key: item.key ?? "",
				label: DefinitionEdit.label(item),
				value: item.value,
				provenance: "game_default" as const,
				resettable: false,
				...(item.omit_when_empty ? { omittedWhenEmpty: true } : {}),
			})),
		);
	},

	/** Rows of a shared profile: the resolved items with this profile's unsaved patches laid over them. */
	rowsOfResolved(resolved: Resolved, overlay: Overlay): ConfigRow[] {
		return resolved.resources
			.filter((resource) => resource.items.length > 0)
			.flatMap((resource) =>
				resource.items.map(({ item, provenance }) => {
					const patch = DefinitionEdit.patchOf(overlay, resource.key, item);
					const patched = patch !== undefined && !patch.remove && patch.value !== undefined;
					return {
						id: DefinitionEdit.rowId(resource.key, item),
						resourceKey: resource.key,
						resourcePath: DefinitionEdit.pathOf(resource),
						path: item.path ?? "",
						category: item.category ?? "",
						key: item.key ?? "",
						label: DefinitionEdit.label(item),
						value: patched ? (patch.value ?? item.value) : item.value,
						provenance: patched ? ("shared_profile" as const) : provenance,
						resettable: patched || provenance === "shared_profile",
						...(item.omit_when_empty ? { omittedWhenEmpty: true } : {}),
					};
				}),
			);
	},

	patchOf(overlay: Overlay, resourceKey: string, item: Pick<ConfigItem, "path" | "category" | "key">): ItemPatch | undefined {
		const id = DefinitionEdit.rowId(resourceKey, item);
		return overlay.resources.find((resource) => resource.key === resourceKey)?.items.find((patch) => DefinitionEdit.rowId(resourceKey, patch) === id);
	},

	setDefinitionValue(definition: Definition, row: ConfigRow, value: string): Definition {
		return {
			...definition,
			resources: definition.resources.map((resource) =>
				resource.key !== row.resourceKey
					? resource
					: { ...resource, items: resource.items.map((item) => (DefinitionEdit.rowId(resource.key, item) === row.id ? { ...item, value } : item)) },
			),
		};
	},

	/** Records `value` as this overlay's patch for the row. */
	setOverlayValue(overlay: Overlay, row: ConfigRow, value: string): Overlay {
		const patch: ItemPatch = {
			...(row.path ? { path: row.path } : {}),
			...(row.category ? { category: row.category } : {}),
			...(row.key ? { key: row.key } : {}),
			value,
		};
		const resources = overlay.resources.some((resource) => resource.key === row.resourceKey)
			? overlay.resources
			: [...overlay.resources, { key: row.resourceKey, items: [] }];
		return {
			...overlay,
			resources: resources.map((resource) =>
				resource.key !== row.resourceKey
					? resource
					: { ...resource, items: [...resource.items.filter((existing) => DefinitionEdit.rowId(resource.key, existing) !== row.id), patch] },
			),
		};
	},

	/** Drops the row's patch so the inherited value applies again; resources left without changes are dropped too. */
	resetOverlayValue(overlay: Overlay, row: ConfigRow): Overlay {
		return {
			...overlay,
			resources: overlay.resources
				.map((resource) =>
					resource.key !== row.resourceKey
						? resource
						: { ...resource, items: resource.items.filter((existing) => DefinitionEdit.rowId(resource.key, existing) !== row.id) },
				)
				.filter(
					(resource) =>
						resource.items.length > 0 ||
						resource.remove === true ||
						resource.define !== undefined ||
						Boolean(resource.path_windows || resource.path_linux),
				),
		};
	},

	/** Records the chosen value of a variable; `null` drops it, so the inherited one applies. */
	setVariable(overlay: Overlay, name: string, value: string | null): Overlay {
		const { variables, ...rest } = overlay;
		const others = Object.entries(variables ?? {}).filter(([existing]) => existing !== name);
		const next = value === null ? others : [...others, [name, value] as const];
		return next.length === 0 ? rest : { ...rest, variables: Object.fromEntries(next) };
	},

	/** `stop` with `changes` laid over it, without what the resulting method does not take. */
	changeStop(stop: Stop, changes: Stop): Stop {
		const next: Stop = { ...stop, ...changes };
		if (next.method === "signal") {
			delete next.command;
			delete next.before;
			delete next.wait_secs;
		}
		if (next.method === "stdin" || next.signal === "sigterm") {
			delete next.signal;
		}
		if (!next.command) {
			delete next.command;
		}
		if (next.graceful_timeout_secs === undefined) {
			delete next.graceful_timeout_secs;
		}
		return next;
	},

	/**
	 * Changes the method, command or signal of an overlay. A stop method replaces all of them at once, so the first change
	 * starts from what is inherited.
	 */
	setOverlayStop(overlay: Overlay, inherited: Stop, changes: Pick<Stop, "method" | "command" | "signal">): Overlay {
		const { graceful_timeout_secs: _timeout, ...base } = inherited;
		const current = overlay.stop?.method ? overlay.stop : { ...base, ...overlay.stop };
		return { ...overlay, stop: DefinitionEdit.changeStop(current, changes) };
	},

	/** Drops the overlay's stop method with its command and signal; its time limit stays. */
	resetOverlayStopMethod(overlay: Overlay): Overlay {
		const { stop, ...rest } = overlay;
		const timeout = stop?.graceful_timeout_secs;
		return timeout === undefined ? (rest as Overlay) : { ...overlay, stop: { graceful_timeout_secs: timeout } };
	},

	setOverlayStopTimeout(overlay: Overlay, seconds: number | undefined): Overlay {
		const { stop, ...rest } = overlay;
		const next = DefinitionEdit.changeStop(stop ?? {}, { graceful_timeout_secs: seconds });
		return Object.keys(next).length === 0 ? (rest as Overlay) : { ...overlay, stop: next };
	},

	/** Sets one system's text of a per-system field; an empty text removes it, and a field without texts is left out. */
	setPerSystem(definition: Definition, field: "profile_folder" | "steam_branch", os: OsName, text: string): Definition {
		const next: PerSystem = { ...definition[field] };
		if (text === "") {
			delete next[os];
		} else {
			next[os] = text;
		}
		const { [field]: _previous, ...rest } = definition;
		return Object.keys(next).length === 0 ? (rest as Definition) : { ...definition, [field]: next };
	},

	optionState(overlay: Overlay, stepKey: string, optionKey: string): boolean | undefined {
		return overlay.launch.find((patch) => patch.step === stepKey)?.options?.[optionKey];
	},

	setOverlayOption(overlay: Overlay, stepKey: string, optionKey: string, enabled: boolean): Overlay {
		const launch = overlay.launch.some((patch) => patch.step === stepKey) ? overlay.launch : [...overlay.launch, { step: stepKey }];
		return {
			...overlay,
			launch: launch.map((patch) => (patch.step === stepKey ? { ...patch, options: { ...patch.options, [optionKey]: enabled } } : patch)),
		};
	},

	/** Steps in start order: ascending priority, equal priorities keep their declared order. */
	startOrder(steps: readonly LaunchStep[]): LaunchStep[] {
		return steps
			.map((step, index) => ({ step, index }))
			.sort((a, b) => (a.step.priority ?? 0) - (b.step.priority ?? 0) || a.index - b.index)
			.map(({ step }) => step);
	},

	/** Arranges steps as `keys` says and numbers the priorities by position, so the saved order is explicit. */
	arrangeSteps(steps: readonly LaunchStep[], keys: readonly string[]): LaunchStep[] {
		const byKey = new Map(steps.map((step) => [step.key, step]));
		const arranged = keys.map((key) => byKey.get(key)).filter((step): step is LaunchStep => step !== undefined);
		for (const step of steps) {
			if (!keys.includes(step.key)) {
				arranged.push(step);
			}
		}
		return arranged.map((step, index) => ({ ...step, priority: index }));
	},

	/** Moves one entry of `keys` to `target`; out-of-range targets leave the order alone. */
	move(keys: readonly string[], from: number, target: number): string[] {
		if (from < 0 || from >= keys.length || target < 0 || target >= keys.length || from === target) {
			return [...keys];
		}
		const next = [...keys];
		const [moved] = next.splice(from, 1);
		if (moved !== undefined) {
			next.splice(target, 0, moved);
		}
		return next;
	},
};

/** A server validation message split into the document location and the text. */
export interface ParsedIssue {
	location: string;
	text: string;
}

/** Reads every `location: message` of a validation answer, including the "N validation issue(s): ...; ..." summary form. */
export function parseIssues(message: string): ParsedIssue[] {
	const body = message.trim().replace(/^(?:\d+ validation issues?\(s\)(?:; first)?: |invalid definition at )/, "");
	return body.split(/; (?=[A-Za-z_]\w*(?:\[\d+\]|\.\w+)*: )/).flatMap((part) => {
		const match = /^([A-Za-z_]\w*(?:\[\d+\]|\.\w+)*): (.+)$/s.exec(part);
		return match?.[1] && match[2] ? [{ location: match[1], text: match[2] }] : [];
	});
}

export function parseIssue(message: string): ParsedIssue | null {
	return parseIssues(message)[0] ?? null;
}

/** The row id of the item a location such as `resources[1].items[0].value` points at, when it exists in `definition`. */
export function itemRowOfLocation(location: string, definition: Definition): string | null {
	const match = /^resources\[(\d+)\]\.items\[(\d+)\]/.exec(location);
	if (!match) {
		return null;
	}
	const resource = definition.resources[Number(match[1])];
	const item = resource?.items[Number(match[2])];
	return resource && item ? DefinitionEdit.rowId(resource.key, item) : null;
}
