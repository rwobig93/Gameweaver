export const MIN_PASSWORD_CHARS = 12;
export const MAX_PASSWORD_CHARS = 128;
const STRONG_PASSWORD_CHARS = 16;

export type StrengthLevel = "empty" | "short" | "long" | "ok" | "strong";

export interface PasswordStrength {
	level: StrengthLevel;
	/** Share of the way to a strong password, 0 to 100. */
	percent: number;
	label: string;
	/** The server accepts the password. */
	acceptable: boolean;
}

/** Length only: the server enforces a length range and no composition rules, so the feedback matches it. */
export function passwordStrength(password: string): PasswordStrength {
	const length = [...password].length;
	if (length === 0) {
		return { level: "empty", percent: 0, label: `Use at least ${MIN_PASSWORD_CHARS} characters`, acceptable: false };
	}
	if (length < MIN_PASSWORD_CHARS) {
		return {
			level: "short",
			percent: Math.round((length / STRONG_PASSWORD_CHARS) * 100),
			label: `Too short: ${length} of ${MIN_PASSWORD_CHARS} characters`,
			acceptable: false,
		};
	}
	if (length > MAX_PASSWORD_CHARS) {
		return { level: "long", percent: 100, label: `Too long: at most ${MAX_PASSWORD_CHARS} characters`, acceptable: false };
	}
	if (length < STRONG_PASSWORD_CHARS) {
		return { level: "ok", percent: Math.round((length / STRONG_PASSWORD_CHARS) * 100), label: "Acceptable; longer is stronger", acceptable: true };
	}
	return { level: "strong", percent: 100, label: "Strong", acceptable: true };
}
