/** A run of text that shares one style. `classes` are CSS class keys such as `fg-1`, `bg-4`, `bold` and `underline`. */
export interface AnsiSpan {
	text: string;
	classes: string[];
}

/** Longest line kept; the rest is replaced by an ellipsis. */
export const MAX_LINE_LENGTH = 4096;

const ESC = 0x1b;
const BEL = 0x07;

/** The 16 base colours in xterm's default rendering, used to fold 256-colour and truecolour values onto the theme tokens. */
const BASE_PALETTE: ReadonlyArray<readonly [number, number, number]> = [
	[0, 0, 0],
	[205, 0, 0],
	[0, 205, 0],
	[205, 205, 0],
	[0, 0, 238],
	[205, 0, 205],
	[0, 205, 205],
	[229, 229, 229],
	[127, 127, 127],
	[255, 0, 0],
	[0, 255, 0],
	[255, 255, 0],
	[92, 92, 255],
	[255, 0, 255],
	[0, 255, 255],
	[255, 255, 255],
];

const CUBE_LEVELS = [0, 95, 135, 175, 215, 255];

function isBidi(code: number): boolean {
	return code === 0x061c || code === 0x200e || code === 0x200f || (code >= 0x202a && code <= 0x202e) || (code >= 0x2066 && code <= 0x2069);
}

/** C0 (except tab), DEL and C1 controls. */
function isControl(code: number): boolean {
	return (code < 0x20 && code !== 0x09) || (code >= 0x7f && code <= 0x9f);
}

/** Removes control characters and bidirectional overrides; tabs stay. */
export function stripUnsafe(text: string): string {
	let out = "";
	for (const char of text) {
		const code = char.codePointAt(0) ?? 0;
		if (!isControl(code) && !isBidi(code)) {
			out += char;
		}
	}
	return out;
}

function nearestBase(r: number, g: number, b: number): number {
	let best = 0;
	let bestDistance = Number.POSITIVE_INFINITY;
	BASE_PALETTE.forEach(([pr, pg, pb], index) => {
		const distance = (pr - r) ** 2 + (pg - g) ** 2 + (pb - b) ** 2;
		if (distance < bestDistance) {
			bestDistance = distance;
			best = index;
		}
	});
	return best;
}

/** Folds an xterm 256-colour index onto the 16 theme colours. */
export function indexedToBase(index: number): number {
	if (index < 16) {
		return index;
	}
	if (index >= 232) {
		const level = 8 + (index - 232) * 10;
		return nearestBase(level, level, level);
	}
	const cube = index - 16;
	return nearestBase(CUBE_LEVELS[Math.floor(cube / 36)] ?? 0, CUBE_LEVELS[Math.floor(cube / 6) % 6] ?? 0, CUBE_LEVELS[cube % 6] ?? 0);
}

interface Style {
	fg: number | null;
	bg: number | null;
	bold: boolean;
	underline: boolean;
}

function classesOf(style: Style): string[] {
	const classes: string[] = [];
	if (style.fg !== null) {
		classes.push(`fg-${style.fg}`);
	}
	if (style.bg !== null) {
		classes.push(`bg-${style.bg}`);
	}
	if (style.bold) {
		classes.push("bold");
	}
	if (style.underline) {
		classes.push("underline");
	}
	return classes;
}

function applySgr(style: Style, params: string): Style {
	const next = { ...style };
	const codes = params === "" ? [0] : params.split(/[;:]/).map((part) => (part === "" ? 0 : Number(part)));
	for (let i = 0; i < codes.length; i += 1) {
		const code = codes[i] ?? 0;
		if (!Number.isFinite(code)) {
			continue;
		}
		if (code === 0) {
			next.fg = null;
			next.bg = null;
			next.bold = false;
			next.underline = false;
		} else if (code === 1) {
			next.bold = true;
		} else if (code === 22) {
			next.bold = false;
		} else if (code === 4) {
			next.underline = true;
		} else if (code === 24) {
			next.underline = false;
		} else if (code >= 30 && code <= 37) {
			next.fg = code - 30;
		} else if (code >= 90 && code <= 97) {
			next.fg = code - 90 + 8;
		} else if (code >= 40 && code <= 47) {
			next.bg = code - 40;
		} else if (code >= 100 && code <= 107) {
			next.bg = code - 100 + 8;
		} else if (code === 39) {
			next.fg = null;
		} else if (code === 49) {
			next.bg = null;
		} else if (code === 38 || code === 48) {
			const mode = codes[i + 1];
			let color: number | null = null;
			if (mode === 5) {
				color = indexedToBase(Math.min(255, Math.max(0, codes[i + 2] ?? 0)));
				i += 2;
			} else if (mode === 2) {
				const [r = 0, g = 0, b = 0] = codes.slice(i + 2, i + 5);
				color = nearestBase(r, g, b);
				i += 4;
			}
			if (color !== null) {
				if (code === 38) {
					next.fg = color;
				} else {
					next.bg = color;
				}
			}
		}
	}
	return next;
}

/**
 * Turns console text into styled spans. Only colour, bold and underline survive; every other escape sequence, control
 * character and bidirectional override is dropped. Output is meant to be rendered as React text nodes.
 */
export function parseAnsi(input: string, maxLength: number = MAX_LINE_LENGTH): AnsiSpan[] {
	const spans: AnsiSpan[] = [];
	let style: Style = { fg: null, bg: null, bold: false, underline: false };
	let buffer = "";
	let visible = 0;
	let truncated = false;

	const flush = (): void => {
		if (buffer !== "") {
			const classes = classesOf(style);
			const last = spans[spans.length - 1];
			if (last && last.classes.join(" ") === classes.join(" ")) {
				last.text += buffer;
			} else {
				spans.push({ text: buffer, classes });
			}
			buffer = "";
		}
	};

	let i = 0;
	while (i < input.length && !truncated) {
		const code = input.charCodeAt(i);
		if (code === ESC) {
			const next = input.charCodeAt(i + 1);
			if (next === 0x5b) {
				// CSI: parameters, intermediates, final byte
				let j = i + 2;
				while (j < input.length && input.charCodeAt(j) >= 0x30 && input.charCodeAt(j) <= 0x3f) {
					j += 1;
				}
				const paramsEnd = j;
				while (j < input.length && input.charCodeAt(j) >= 0x20 && input.charCodeAt(j) <= 0x2f) {
					j += 1;
				}
				const final = input[j];
				if (final === "m" && j === paramsEnd) {
					flush();
					style = applySgr(style, input.slice(i + 2, paramsEnd));
				}
				i = final === undefined ? input.length : j + 1;
			} else if (next === 0x5d || next === 0x50 || next === 0x5f || next === 0x5e || next === 0x58) {
				// OSC, DCS, APC, PM, SOS: skip to the string terminator
				let j = i + 2;
				while (j < input.length && input.charCodeAt(j) !== BEL && input.charCodeAt(j) !== ESC) {
					j += 1;
				}
				i = input.charCodeAt(j) === ESC ? j + 2 : j + 1;
			} else {
				i += 2;
			}
			continue;
		}
		const point = input.codePointAt(i) ?? 0;
		const char = String.fromCodePoint(point);
		i += char.length;
		if (isControl(point) || isBidi(point)) {
			continue;
		}
		if (visible >= maxLength) {
			buffer += "…";
			truncated = true;
			break;
		}
		buffer += char;
		visible += 1;
	}
	flush();
	return spans;
}

/** The text of a line without any styling, cleaned the same way as `parseAnsi`. */
export function plainText(input: string): string {
	return parseAnsi(input)
		.map((span) => span.text)
		.join("");
}
