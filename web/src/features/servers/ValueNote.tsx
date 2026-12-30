import { Text } from "@/components/ui";

export interface ValueNoteProps {
	help: string | null;
	/** Shown only as an `https` link. */
	url: string | null;
}

/** What a game says about one of its values, with the link to the official page. */
export function ValueNote({ help, url }: ValueNoteProps) {
	const href = url?.startsWith("https://") ? url : null;
	if (!help && !href) {
		return null;
	}
	return (
		<Text tone="muted" size="sm">
			{help}{" "}
			{href ? (
				<a href={href} target="_blank" rel="noopener noreferrer">
					{new URL(href).hostname} (opens in a new tab)
				</a>
			) : null}
		</Text>
	);
}
