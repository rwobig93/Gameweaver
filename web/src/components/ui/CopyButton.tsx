import { useEffect, useState } from "react";
import { MdCheck, MdContentCopy } from "react-icons/md";
import { IconButton } from "./Button";

export interface CopyButtonProps {
	text: string;
	label?: string;
}

const RESET_MS = 2000;

/**
 * Copies through a temporary selected field, for addresses without `navigator.clipboard` (plain HTTP). The field sits
 * next to `anchor`, because a dialog takes the focus back from anything outside itself.
 */
function copyBySelection(text: string, anchor: HTMLElement): boolean {
	const field = document.createElement("textarea");
	field.value = text;
	field.readOnly = true;
	field.className = "gw-sr-only";
	field.setAttribute("aria-hidden", "true");
	anchor.after(field);
	try {
		field.focus({ preventScroll: true });
		field.select();
		return document.execCommand("copy");
	} catch {
		return false;
	} finally {
		field.remove();
		anchor.focus({ preventScroll: true });
	}
}

export function CopyButton({ text, label = "Copy" }: CopyButtonProps) {
	const [copied, setCopied] = useState(false);
	const [failed, setFailed] = useState(false);

	useEffect(() => {
		if (!copied) {
			return;
		}
		const timer = window.setTimeout(() => setCopied(false), RESET_MS);
		return () => window.clearTimeout(timer);
	}, [copied]);

	const copy = async (button: HTMLElement) => {
		setFailed(false);
		try {
			await navigator.clipboard.writeText(text);
			setCopied(true);
		} catch {
			if (copyBySelection(text, button)) {
				setCopied(true);
			} else {
				setFailed(true);
			}
		}
	};

	return (
		<>
			<IconButton label={label} intent="neutral" onClick={(event) => void copy(event.currentTarget)}>
				{copied ? <MdCheck /> : <MdContentCopy />}
			</IconButton>
			<span className={failed ? undefined : "gw-sr-only"} role="status">
				{copied ? "Copied to clipboard" : failed ? "Copy failed. Select the text and copy it yourself." : ""}
			</span>
		</>
	);
}
