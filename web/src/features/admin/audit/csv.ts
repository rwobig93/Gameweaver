import type { AuditEvent } from "./api";

const COLUMNS = ["at", "actor_display", "actor_type", "actor_id", "action", "target_type", "target_id", "outcome", "ip", "request_id", "summary"] as const;

/** Characters that make a spreadsheet read a cell as a formula. */
const FORMULA_START = /^[=+\-@\t\r]/;

/**
 * One CSV field. Text starting with a formula character gets a leading apostrophe so a spreadsheet shows it as text,
 * and a field with a quote, comma or line break is quoted with doubled quotes.
 */
export function csvField(value: string | null | undefined): string {
	let text = value ?? "";
	if (FORMULA_START.test(text)) {
		text = `'${text}`;
	}
	return /[",\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

/** The events as CSV with a header row and CRLF line ends; the change diff is left out because it can hold structured values. */
export function auditCsv(events: readonly AuditEvent[]): string {
	const rows = events.map((event) => COLUMNS.map((column) => csvField(event[column])).join(","));
	return [COLUMNS.join(","), ...rows].join("\r\n").concat("\r\n");
}
