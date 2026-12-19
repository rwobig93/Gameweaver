import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { useEffect, useRef } from "react";
import { type AnsiSpan, parseAnsi } from "./ansi";
import type { ConsoleItem } from "./buffer";
import classes from "./Console.module.css";
import { safeHref } from "./segments";

export const XTERM_SCROLLBACK = 5000;

export interface XtermViewProps {
	items: readonly ConsoleItem[];
	/** Accessible name of the terminal. */
	label: string;
	/** Raw keystrokes typed into the terminal; leave out for a read-only view. */
	onData?: (data: string) => void;
}

/** Re-encodes parsed spans as plain SGR colour codes so no other escape from the game reaches the terminal. */
export function spansToSgr(spans: readonly AnsiSpan[]): string {
	return spans
		.map((span) => {
			const codes: string[] = [];
			for (const name of span.classes) {
				const [kind, index] = name.split("-");
				if (kind === "fg") {
					codes.push(`38;5;${index}`);
				} else if (kind === "bg") {
					codes.push(`48;5;${index}`);
				} else if (name === "bold") {
					codes.push("1");
				} else if (name === "underline") {
					codes.push("4");
				}
			}
			return codes.length > 0 ? `\u001b[${codes.join(";")}m${span.text}\u001b[0m` : span.text;
		})
		.join("");
}

/** Interactive terminal view. Links open only for http and https, and window or title control sequences are not honoured. */
export default function XtermTerminal({ items, label, onData }: XtermViewProps) {
	const host = useRef<HTMLDivElement>(null);
	const terminal = useRef<Terminal | null>(null);
	const written = useRef(0);
	const onDataRef = useRef(onData);

	useEffect(() => {
		onDataRef.current = onData;
	}, [onData]);

	useEffect(() => {
		const element = host.current;
		if (!element) {
			return;
		}
		const term = new Terminal({
			scrollback: XTERM_SCROLLBACK,
			convertEol: true,
			cursorBlink: false,
			allowProposedApi: false,
			screenReaderMode: true,
			linkHandler: {
				allowNonHttpProtocols: false,
				activate: (_event, text) => {
					const href = safeHref(text);
					if (href) {
						window.open(href, "_blank", "noopener,noreferrer");
					}
				},
			},
		});
		term.open(element);
		const subscription = term.onData((data) => onDataRef.current?.(data));
		terminal.current = term;
		written.current = 0;
		return () => {
			subscription.dispose();
			term.dispose();
			terminal.current = null;
		};
	}, []);

	useEffect(() => {
		const term = terminal.current;
		if (!term) {
			return;
		}
		for (const item of items) {
			if (item.kind === "line" && item.seq > written.current) {
				term.writeln(spansToSgr(parseAnsi(item.text)));
				written.current = item.seq;
			}
		}
	}, [items]);

	return <section ref={host} className={classes.xterm} aria-label={label} />;
}
