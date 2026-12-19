import type { Schedule, ScheduleBody, ScheduleKind, TaskAction } from "./api";

/** Longest warning lead time the server accepts, in seconds. */
export const MAX_WARN_SECS = 3600;

/** What each action is called and what it needs, for the form and the list. */
export const ACTIONS: ReadonlyArray<{ value: TaskAction; label: string; hint: string }> = [
	{ value: "restart", label: "Restart the server", hint: "Needs the start and stop permissions. Restarts every launch step." },
	{ value: "command", label: "Send a console line", hint: "Needs the console write permission." },
	{ value: "rcon", label: "Run an RCON command", hint: "Needs the console write permission and RCON set up on the game." },
	{ value: "backup", label: "Back up", hint: "Needs the backup permission. Counts for the server's backup retention." },
	{ value: "update", label: "Update the game", hint: "Needs the edit permission." },
	{ value: "cleanup", label: "Delete old log files", hint: "Needs the file write permission." },
];

/** Ready-made cadences for the cron helper. */
export const PRESETS: ReadonlyArray<{ value: string; label: string; kind: ScheduleKind; schedule: string }> = [
	{ value: "daily-04", label: "Every day at 04:00", kind: "daily_at", schedule: "04:00" },
	{ value: "every-6h", label: "Every 6 hours", kind: "cron", schedule: "0 */6 * * *" },
	{ value: "monday-04", label: "Every Monday at 04:00", kind: "cron", schedule: "0 4 * * 1" },
	{ value: "every-30m", label: "Every 30 minutes", kind: "cron", schedule: "*/30 * * * *" },
];

/** The editable state of the schedule form; numbers stay text until they are checked. */
export interface FormState {
	name: string;
	kind: ScheduleKind;
	schedule: string;
	tz: string;
	action: TaskAction;
	line: string;
	command: string;
	validate: boolean;
	root: string;
	globs: string;
	olderThanDays: string;
	warnBeforeMinutes: string;
	warnTemplate: string;
	warnVia: "console" | "rcon";
	missedPolicy: "skip" | "run_once";
	enabled: boolean;
}

/** A new schedule: a daily restart at 04:00 in `tz`. */
export function emptyForm(tz: string): FormState {
	return {
		name: "",
		kind: "daily_at",
		schedule: "04:00",
		tz,
		action: "restart",
		line: "",
		command: "",
		validate: false,
		root: "logs",
		globs: "*.log",
		olderThanDays: "14",
		warnBeforeMinutes: "0",
		warnTemplate: "say Restarting in {minutes} minutes",
		warnVia: "console",
		missedPolicy: "skip",
		enabled: true,
	};
}

const KINDS: readonly ScheduleKind[] = ["cron", "daily_at"];
const WARN_VIA: readonly FormState["warnVia"][] = ["console", "rcon"];
const MISSED: readonly FormState["missedPolicy"][] = ["skip", "run_once"];

/** The schema types these fields as plain strings; a value this UI does not know falls back to `fallback`. */
function oneOf<T extends string>(allowed: readonly T[], value: string, fallback: T): T {
	return allowed.find((item) => item === value) ?? fallback;
}

function record(value: unknown): Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}

function text(value: unknown): string {
	return typeof value === "string" ? value : "";
}

/** The form state that edits `schedule`. */
export function formOf(schedule: Schedule): FormState {
	const params = record(schedule.params);
	return {
		name: schedule.name,
		kind: oneOf(KINDS, schedule.kind, "cron"),
		schedule: schedule.schedule,
		tz: schedule.tz,
		action: oneOf(
			ACTIONS.map((item) => item.value),
			schedule.action,
			"restart",
		),
		line: text(params.line),
		command: text(params.command),
		validate: params.validate === true,
		root: text(params.root) || "logs",
		globs: Array.isArray(params.globs) ? params.globs.filter((g): g is string => typeof g === "string").join(", ") : "*.log",
		olderThanDays: typeof params.older_than_days === "number" ? String(params.older_than_days) : "14",
		warnBeforeMinutes: String(Math.round(schedule.warn_before_secs / 60)),
		warnTemplate: schedule.warn_command_template ?? "",
		warnVia: oneOf(WARN_VIA, schedule.warn_via, "console"),
		missedPolicy: oneOf(MISSED, schedule.missed_policy, "skip"),
		enabled: schedule.enabled,
	};
}

function whole(value: string, min: number, max: number): number | null {
	if (!/^\d{1,5}$/.test(value.trim())) {
		return null;
	}
	const n = Number(value);
	return n >= min && n <= max ? n : null;
}

/** Problems of `form` by field, empty when it can be sent. The server checks everything again. */
export function problems(form: FormState): Record<string, string> {
	const found: Record<string, string> = {};
	if (form.name.trim() === "" || form.name.trim().length > 64) {
		found.name = "Enter a name of up to 64 characters";
	}
	if (form.schedule.trim() === "") {
		found.schedule = form.kind === "cron" ? "Enter five cron fields" : "Enter a time such as 04:00";
	}
	if (form.action === "command" && form.line.trim() === "") {
		found.line = "Enter the line to send";
	}
	if (form.action === "rcon" && form.command.trim() === "") {
		found.command = "Enter the command to run";
	}
	if (form.action === "cleanup") {
		if (form.root.trim() === "") {
			found.root = "Name the log directory";
		}
		if (globsOf(form.globs).length === 0) {
			found.globs = "Enter at least one pattern such as *.log";
		}
		if (whole(form.olderThanDays, 1, 3650) === null) {
			found.olderThanDays = "Enter 1 to 3650 days";
		}
	}
	const minutes = whole(form.warnBeforeMinutes, 0, MAX_WARN_SECS / 60);
	if (minutes === null) {
		found.warnBeforeMinutes = "Enter 0 to 60 minutes";
	} else if (minutes > 0 && form.warnTemplate.trim() === "") {
		found.warnTemplate = "Enter the warning text";
	}
	return found;
}

/** The patterns in a comma or line separated list. */
export function globsOf(textValue: string): string[] {
	return textValue
		.split(/[,\n]/)
		.map((g) => g.trim())
		.filter((g) => g !== "");
}

function paramsOf(form: FormState): Record<string, unknown> {
	switch (form.action) {
		case "command":
			return { line: form.line };
		case "rcon":
			return { command: form.command };
		case "update":
			return { validate: form.validate };
		case "cleanup":
			return { root: form.root.trim(), globs: globsOf(form.globs), older_than_days: Number(form.olderThanDays) };
		default:
			return {};
	}
}

/** The request body for `form`; call only when [`problems`] is empty. */
export function bodyOf(form: FormState): ScheduleBody {
	const minutes = Number(form.warnBeforeMinutes);
	return {
		name: form.name.trim(),
		kind: form.kind,
		schedule: form.schedule.trim(),
		tz: form.tz.trim(),
		action: form.action,
		params: paramsOf(form),
		warn_before_secs: minutes * 60,
		warn_command_template: minutes > 0 ? form.warnTemplate.trim() : "",
		warn_via: form.warnVia,
		missed_policy: form.missedPolicy,
		enabled: form.enabled,
	};
}

/** A short description of when a schedule runs. */
export function cadenceText(schedule: Pick<Schedule, "kind" | "schedule" | "tz">): string {
	return schedule.kind === "daily_at" ? `Every day at ${schedule.schedule} (${schedule.tz})` : `Cron ${schedule.schedule} (${schedule.tz})`;
}
