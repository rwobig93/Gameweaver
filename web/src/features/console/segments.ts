/** A piece of line text: plain, a search match, or an http(s) link. */
export interface Segment {
	text: string;
	href?: string;
	match?: boolean;
}

const URL_PATTERN = /https?:\/\/[^\s<>"'`]+/g;
const TRAILING = /[.,;:!?)\]}]+$/;

/** Returns the URL when it parses and uses http or https, otherwise null. */
export function safeHref(candidate: string): string | null {
	try {
		const url = new URL(candidate);
		return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
	} catch {
		return null;
	}
}

function splitMatches(text: string, query: string, href?: string): Segment[] {
	if (query === "") {
		return [href ? { text, href } : { text }];
	}
	const lower = text.toLowerCase();
	const needle = query.toLowerCase();
	const parts: Segment[] = [];
	let from = 0;
	for (let at = lower.indexOf(needle); at !== -1; at = lower.indexOf(needle, from)) {
		if (at > from) {
			parts.push(href ? { text: text.slice(from, at), href } : { text: text.slice(from, at) });
		}
		parts.push(href ? { text: text.slice(at, at + needle.length), href, match: true } : { text: text.slice(at, at + needle.length), match: true });
		from = at + needle.length;
	}
	if (from < text.length) {
		parts.push(href ? { text: text.slice(from), href } : { text: text.slice(from) });
	}
	return parts;
}

/** Splits text at links and search matches. Case-insensitive; an empty query matches nothing. */
export function segmentText(text: string, query: string): Segment[] {
	const segments: Segment[] = [];
	let from = 0;
	for (const found of text.matchAll(URL_PATTERN)) {
		const raw = found[0].replace(TRAILING, "");
		const href = safeHref(raw);
		if (!href) {
			continue;
		}
		if (found.index > from) {
			segments.push(...splitMatches(text.slice(from, found.index), query));
		}
		segments.push(...splitMatches(raw, query, href));
		from = found.index + raw.length;
	}
	if (from < text.length) {
		segments.push(...splitMatches(text.slice(from), query));
	}
	return segments;
}
