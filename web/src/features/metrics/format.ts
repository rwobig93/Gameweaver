import { dateTimeFormat } from "@/lib/format/dateTime";

const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB"];

export function formatBytes(bytes: number): string {
	let value = Math.max(0, bytes);
	let unit = 0;
	while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
		value /= 1024;
		unit += 1;
	}
	return `${unit === 0 ? Math.round(value) : value.toFixed(value >= 100 ? 0 : 1)} ${BYTE_UNITS[unit]}`;
}

export function formatRate(bytesPerSec: number): string {
	return `${formatBytes(bytesPerSec)}/s`;
}

export function formatPercent(value: number): string {
	return `${value.toFixed(value >= 100 ? 0 : 1)}%`;
}

export function formatCount(value: number): string {
	return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

/** Clock time for short ranges, date and time for longer ones. */
export function formatTime(ms: number, withDate: boolean): string {
	return withDate
		? dateTimeFormat.custom(ms, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })
		: dateTimeFormat.time(ms, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

/** Rounds a maximum up to a tidy axis bound (1, 2, 5 times a power of ten). */
export function niceMax(value: number): number {
	if (value <= 0) {
		return 1;
	}
	const power = 10 ** Math.floor(Math.log10(value));
	const scaled = value / power;
	return (scaled <= 1 ? 1 : scaled <= 2 ? 2 : scaled <= 5 ? 5 : 10) * power;
}
