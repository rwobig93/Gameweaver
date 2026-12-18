import { useEffect, useState } from "react";
import { MdCheck, MdContentCopy } from "react-icons/md";
import { IconButton } from "./Button";

export interface CopyButtonProps {
	text: string;
	label?: string;
}

const RESET_MS = 2000;

export function CopyButton({ text, label = "Copy" }: CopyButtonProps) {
	const [copied, setCopied] = useState(false);
	const [failed, setFailed] = useState(false);

	useEffect(() => {
		if (!copied && !failed) {
			return;
		}
		const timer = window.setTimeout(() => {
			setCopied(false);
			setFailed(false);
		}, RESET_MS);
		return () => window.clearTimeout(timer);
	}, [copied, failed]);

	const copy = async () => {
		try {
			await navigator.clipboard.writeText(text);
			setCopied(true);
		} catch {
			setFailed(true);
		}
	};

	return (
		<>
			<IconButton label={label} intent="secondary" onClick={copy}>
				{copied ? <MdCheck /> : <MdContentCopy />}
			</IconButton>
			<span className="gw-sr-only" role="status">
				{copied ? "Copied to clipboard" : failed ? "Copy failed" : ""}
			</span>
		</>
	);
}
