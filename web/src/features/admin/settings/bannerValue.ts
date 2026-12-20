export const LEVELS = ["info", "warning", "error"] as const;
export type BannerLevel = (typeof LEVELS)[number];
export const MAX_MARKDOWN_BYTES = 2048;

export interface BannerValue {
	enabled: boolean;
	level: BannerLevel;
	markdown: string;
}

/** Reads a stored banner setting; anything malformed counts as an empty, hidden banner. */
export function readBanner(value: unknown): BannerValue {
	const record = typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
	const level = LEVELS.find((candidate) => candidate === record.level) ?? "info";
	return { enabled: record.enabled === true, level, markdown: typeof record.markdown === "string" ? record.markdown : "" };
}
