import DOMPurify from "dompurify";
import { marked } from "marked";
import { useMemo } from "react";

/** Named allowlists; extend here rather than passing tags from call sites. */
const PROFILES = {
	banner: ["a", "b", "i", "strong", "em", "code", "br", "p"],
	"store-description": ["a", "b", "i", "strong", "em", "code", "br", "p", "ul", "ol", "li", "h1", "h2", "h3", "h4", "h5", "h6"],
} as const;

export type SafeRichTextProfile = keyof typeof PROFILES;

/** Only https and mailto links survive; relative, javascript, data and every other scheme are dropped. */
const ALLOWED_URI = /^(?:https:|mailto:)/i;

const purifier = DOMPurify(window);
purifier.addHook("afterSanitizeAttributes", (node) => {
	if (node.nodeName === "A") {
		node.setAttribute("target", "_blank");
		node.setAttribute("rel", "noopener noreferrer");
	}
});

/** Sanitises untrusted markdown or HTML against a named profile and returns an HTML string. */
export function sanitizeRichText(source: string, profile: SafeRichTextProfile, format: "markdown" | "html"): string {
	const html = format === "markdown" ? (marked.parse(source, { async: false, gfm: true }) as string) : source;
	return purifier.sanitize(html, {
		ALLOWED_TAGS: [...PROFILES[profile]],
		ALLOWED_ATTR: ["href"],
		ALLOWED_URI_REGEXP: ALLOWED_URI,
		ALLOW_DATA_ATTR: false,
		ALLOW_ARIA_ATTR: false,
	});
}

export interface SafeRichTextProps {
	source: string;
	profile: SafeRichTextProfile;
	format?: "markdown" | "html";
	className?: string;
}

/** The only component allowed to render HTML; everything else renders text. */
export function SafeRichText({ source, profile, format = "markdown", className }: SafeRichTextProps) {
	const html = useMemo(() => sanitizeRichText(source, profile, format), [source, profile, format]);
	return <div className={className} dangerouslySetInnerHTML={{ __html: html }} />;
}
