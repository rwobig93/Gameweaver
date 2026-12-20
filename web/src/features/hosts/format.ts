import { formatDateTime as formatInZone } from "@/lib/format/dateTime";

/** "3 d 4 h", "5 h 12 min" or "under a minute" for a span in seconds. */
export function formatUptime(seconds: number): string {
	const minutes = Math.floor(Math.max(0, seconds) / 60);
	if (minutes < 1) {
		return "under a minute";
	}
	const days = Math.floor(minutes / 1440);
	const hours = Math.floor((minutes % 1440) / 60);
	if (days > 0) {
		return `${days} d ${hours} h`;
	}
	return hours > 0 ? `${hours} h ${minutes % 60} min` : `${minutes} min`;
}

/** "m:ss" for the time left until `expiresAt`; null once it has passed or when the time is unreadable. */
export function formatCountdown(expiresAt: string, now: number): string | null {
	const target = Date.parse(expiresAt);
	if (!Number.isFinite(target) || target <= now) {
		return null;
	}
	const total = Math.ceil((target - now) / 1000);
	const hours = Math.floor(total / 3600);
	const minutes = Math.floor((total % 3600) / 60);
	const seconds = total % 60;
	const pad = (value: number): string => String(value).padStart(2, "0");
	return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

export function formatDateTime(value: string | null | undefined): string {
	if (!value) {
		return "Never";
	}
	const ms = Date.parse(value);
	return Number.isFinite(ms) ? formatInZone(ms) : "Unknown";
}

const MIN_PORT = 1024;
const MAX_PORT = 65535;

/** Mirrors the server's check of port ranges; returns the normalised text or an error message. */
export function checkPortRanges(raw: string): { ok: true; value: string } | { ok: false; message: string } {
	const bad = { ok: false, message: `Use comma-separated ports or ranges between ${MIN_PORT} and ${MAX_PORT}, such as 27015-27050,7777` } as const;
	const text = raw.replace(/\s+/g, "");
	if (text === "") {
		return { ok: true, value: "" };
	}
	for (const part of text.split(",")) {
		const match = /^(\d{1,5})(?:-(\d{1,5}))?$/.exec(part);
		if (!match) {
			return bad;
		}
		const low = Number(match[1]);
		const high = match[2] === undefined ? low : Number(match[2]);
		if (low < MIN_PORT || high > MAX_PORT || low > high) {
			return bad;
		}
	}
	return { ok: true, value: text };
}

/** Whether `port` lies inside the comma-separated `ranges`; an empty text allows any port. */
export function portInRanges(ranges: string, port: number): boolean {
	if (ranges.trim() === "") {
		return true;
	}
	return ranges.split(",").some((part) => {
		const [first, second] = part.split("-");
		const low = Number(first);
		const high = second === undefined ? low : Number(second);
		return port >= low && port <= high;
	});
}

/** How close the host's client certificate is to its end: `none` without a certificate, `soon` within `soonDays`. */
export function certificateState(expiresAt: string | null | undefined, now: number, soonDays = 7): "none" | "ok" | "soon" | "expired" {
	if (!expiresAt) {
		return "none";
	}
	const end = Date.parse(expiresAt);
	if (!Number.isFinite(end)) {
		return "none";
	}
	if (end <= now) {
		return "expired";
	}
	return end - now < soonDays * 86_400_000 ? "soon" : "ok";
}
