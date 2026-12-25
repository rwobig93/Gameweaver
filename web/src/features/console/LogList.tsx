import { memo, type ReactNode, useLayoutEffect, useMemo, useRef, useState } from "react";
import { MdArrowDownward, MdDownload } from "react-icons/md";
import { Button, Switch, TextField } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import { parseAnsi, plainText } from "./ansi";
import type { ConsoleItem } from "./buffer";
import classes from "./Console.module.css";
import { downloadText } from "./download";
import { segmentText } from "./segments";

/** How close to the end counts as being at the end, in pixels. */
const BOTTOM_SLACK = 8;

export interface LogListProps {
	items: readonly ConsoleItem[];
	/** Accessible name of the log region. */
	label: string;
	/** DOM id of the log region, so a neighbouring control can move focus to it. */
	id?: string;
	/** Items ever received; lets "Jump to latest" count past the buffer cap. Defaults to `items.length`. */
	total?: number;
	/** Older output exists on the server but is not shown. */
	truncated?: boolean;
	/** File name for "Download visible" without extension. */
	fileName?: string;
	/** Message while there is nothing to show. */
	emptyText?: string;
	/** Extra controls placed after the built-in ones, for example a full-log download. */
	actions?: ReactNode;
}

function clock(at: number): string {
	const date = new Date(at);
	const part = (n: number): string => String(n).padStart(2, "0");
	return `${part(date.getHours())}:${part(date.getMinutes())}:${part(date.getSeconds())}`;
}

function lineText(item: ConsoleItem): string {
	return item.kind === "gap" ? gapText(item.lost) : plainText(item.text);
}

function gapText(lost: number | null): string {
	return lost === null ? "Some lines were skipped" : `${lost} ${lost === 1 ? "line" : "lines"} skipped`;
}

/** Pairs each piece with the character offset it starts at, which is a stable key within one line. */
function withOffsets<T extends { text: string }>(pieces: readonly T[]): Array<[number, T]> {
	let offset = 0;
	return pieces.map((piece) => {
		const entry: [number, T] = [offset, piece];
		offset += piece.text.length;
		return entry;
	});
}

const Text = memo(function Text({ text, query }: { text: string; query: string }) {
	return (
		<>
			{withOffsets(parseAnsi(text)).map(([spanOffset, span]) => {
				const cls = cx(...span.classes.map((name) => classes[name]), span.classes.some((name) => name.startsWith("bg-")) && classes.onBackground);
				return (
					<span key={spanOffset} className={cls || undefined}>
						{withOffsets(segmentText(span.text, query)).map(([offset, segment]) =>
							segment.href ? (
								<a key={offset} href={segment.href} target="_blank" rel="noopener noreferrer" className={classes.link}>
									{segment.match ? <mark className={classes.mark}>{segment.text}</mark> : segment.text}
								</a>
							) : segment.match ? (
								<mark key={offset} className={classes.mark}>
									{segment.text}
								</mark>
							) : (
								segment.text
							),
						)}
					</span>
				);
			})}
		</>
	);
});

const Row = memo(function Row({ item, query, timestamps }: { item: ConsoleItem; query: string; timestamps: boolean }) {
	if (item.kind === "gap") {
		return <div className={classes.gap}>{gapText(item.lost)}</div>;
	}
	const tone = item.kind === "note" ? classes.note : item.stream === "stderr" ? classes.stderr : item.stream === "input" ? classes.input : undefined;
	return (
		<div className={cx(classes.row, tone)}>
			{timestamps ? <span className={classes.time}>{clock(item.at)}</span> : null}
			<span className={classes.text}>
				<Text text={item.text} query={query} />
			</span>
		</div>
	);
});

/**
 * Read-only console output. It follows the newest line until the user scrolls up, then offers "Jump to latest". The
 * region is `role="log"` with `aria-live="off"` so screen readers are not flooded; pausing and resuming are announced
 * through a separate status region.
 */
export function LogList({ items, label, id, total, truncated = false, fileName = "console", emptyText = "No output yet", actions }: LogListProps) {
	const scroller = useRef<HTMLDivElement>(null);
	const [query, setQuery] = useState("");
	const [matchesOnly, setMatchesOnly] = useState(false);
	const [wrap, setWrap] = useState(false);
	const [timestamps, setTimestamps] = useState(false);
	const [pausedAt, setPausedAt] = useState<number | null>(null);
	const received = total ?? items.length;
	const following = pausedAt === null;

	const needle = query.trim();
	const visible = useMemo(() => {
		if (!matchesOnly || needle === "") {
			return items;
		}
		const lower = needle.toLowerCase();
		return items.filter((item) => item.kind !== "gap" && lineText(item).toLowerCase().includes(lower));
	}, [items, matchesOnly, needle]);

	// biome-ignore lint/correctness/useExhaustiveDependencies: new output must re-pin the view to the end while following
	useLayoutEffect(() => {
		const element = scroller.current;
		if (following && element) {
			element.scrollTop = element.scrollHeight;
		}
	}, [following, visible]);

	const onScroll = (): void => {
		const element = scroller.current;
		if (!element) {
			return;
		}
		const atEnd = element.scrollHeight - element.scrollTop - element.clientHeight <= BOTTOM_SLACK;
		if (atEnd && pausedAt !== null) {
			setPausedAt(null);
		} else if (!atEnd && pausedAt === null) {
			setPausedAt(received);
		}
	};

	const download = (): void => {
		const text = visible
			.map((item) => (item.kind === "line" || item.kind === "note" ? `${new Date(item.at).toISOString()} ${lineText(item)}` : lineText(item)))
			.join("\n");
		downloadText(`${fileName}.txt`, `${text}\n`);
	};

	const unseen = pausedAt === null ? 0 : Math.max(0, received - pausedAt);

	return (
		<div className={classes.console}>
			<div className={classes.toolbar}>
				<div className={classes.search}>
					<TextField
						label="Search output"
						type="search"
						value={query}
						onChange={(event) => setQuery(event.target.value)}
						autoComplete="off"
						spellCheck={false}
					/>
				</div>
				<Switch label="Matches only" checked={matchesOnly} onCheckedChange={setMatchesOnly} disabled={needle === ""} />
				<Switch label="Wrap lines" checked={wrap} onCheckedChange={setWrap} />
				<Switch label="Timestamps" checked={timestamps} onCheckedChange={setTimestamps} />
				<Button intent="neutral" startIcon={<MdDownload aria-hidden="true" />} onClick={download} disabled={visible.length === 0}>
					Download visible
				</Button>
				{actions}
			</div>
			<div className={classes.frame}>
				<div
					ref={scroller}
					id={id}
					role="log"
					aria-live="off"
					aria-label={label}
					// biome-ignore lint/a11y/noNoninteractiveTabindex: a scrollable log must be focusable so the keyboard can scroll it
					tabIndex={0} // eslint-disable-line jsx-a11y/no-noninteractive-tabindex
					className={cx(classes.log, wrap && classes.wrap)}
					onScroll={onScroll}
				>
					{truncated ? <div className={classes.notice}>Earlier output is not shown</div> : null}
					{visible.length === 0 ? <div className={classes.empty}>{needle !== "" && matchesOnly ? "No lines match" : emptyText}</div> : null}
					{visible.map((item) => (
						<Row key={item.id} item={item} query={needle} timestamps={timestamps} />
					))}
				</div>
				{following ? null : (
					<Button className={classes.jump} variant="filled" startIcon={<MdArrowDownward aria-hidden="true" />} onClick={() => setPausedAt(null)}>
						{unseen > 0 ? `Jump to latest (${unseen} new)` : "Jump to latest"}
					</Button>
				)}
			</div>
			<span role="status" className="gw-sr-only">
				{following ? "Following latest output" : "Paused. Scroll to the end or use Jump to latest to follow again"}
			</span>
		</div>
	);
}
