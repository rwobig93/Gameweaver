import type { ConsoleStream } from "@/lib/protocol/gen/woven/ConsoleStream";

/** Most items (lines and markers) the console keeps in memory. */
export const BUFFER_CAP = 10_000;

export interface LineItem {
	kind: "line";
	/** Stable key: `l<seq>`. */
	id: string;
	seq: number;
	at: number;
	stream: ConsoleStream;
	text: string;
}

export interface GapItem {
	kind: "gap";
	id: string;
	/** Number of the last line before the gap. */
	afterSeq: number;
	/** Lines lost, when known. */
	lost: number | null;
}

/** A client-side line such as an RCON reply; it never comes from the stream. */
export interface NoteItem {
	kind: "note";
	id: string;
	at: number;
	text: string;
}

export type ConsoleItem = LineItem | GapItem | NoteItem;

export interface RawLine {
	at: number;
	stream: ConsoleStream;
	text: string;
}

function order(item: ConsoleItem): number {
	return item.kind === "line" ? item.seq : item.kind === "gap" ? item.afterSeq + 0.5 : Number.POSITIVE_INFINITY;
}

/**
 * Bounded, mutable store of console items. Lines at or below the newest seen number are ignored, so a snapshot and the
 * live stream can overlap. The caller copies with `snapshot()` once per frame.
 */
export class ConsoleBuffer {
	readonly #cap: number;
	#items: ConsoleItem[] = [];
	#lastSeq = 0;
	#total = 0;
	#notes = 0;

	public constructor(cap: number = BUFFER_CAP) {
		this.#cap = cap;
	}

	/** Items ever accepted, including those evicted; lets a view count what arrived while it was paused. */
	public get total(): number {
		return this.#total;
	}

	public get size(): number {
		return this.#items.length;
	}

	public snapshot(): ConsoleItem[] {
		return this.#items.slice();
	}

	public clear(): void {
		this.#items = [];
		this.#lastSeq = 0;
		this.#total = 0;
	}

	/** Appends lines numbered `firstSeq` onward. Returns how many were new. */
	public append(firstSeq: number, lines: readonly RawLine[]): number {
		let added = 0;
		lines.forEach((line, offset) => {
			const seq = firstSeq + offset;
			if (seq > this.#lastSeq) {
				this.#items.push({ kind: "line", id: `l${seq}`, seq, at: line.at, stream: line.stream, text: line.text });
				this.#lastSeq = seq;
				added += 1;
			}
		});
		this.#total += added;
		this.#trim();
		return added;
	}

	public gap(afterSeq: number, lost: number | null): void {
		this.#items.push({ kind: "gap", id: `g${afterSeq}-${this.#total}`, afterSeq, lost });
		this.#lastSeq = Math.max(this.#lastSeq, afterSeq);
		this.#total += 1;
		this.#trim();
	}

	public note(text: string): void {
		this.#notes += 1;
		this.#items.push({ kind: "note", id: `n${this.#notes}`, at: Date.now(), text });
		this.#total += 1;
		this.#trim();
	}

	/**
	 * Replaces the history with a fetched snapshot, keeping live items newer than it. `restarted` drops everything held
	 * because line numbers began again.
	 */
	public replace(items: readonly ConsoleItem[], lastSeq: number, restarted = false): void {
		const keep = restarted
			? []
			: this.#items.filter((item) => item.kind === "note" || (item.kind === "line" ? item.seq > lastSeq : item.afterSeq > lastSeq));
		const merged = [...items, ...keep].sort((a, b) => order(a) - order(b));
		this.#total += Math.max(0, merged.length - this.#items.length);
		this.#items = merged;
		this.#lastSeq = Math.max(lastSeq, ...keep.map((item) => (item.kind === "line" ? item.seq : 0)));
		this.#trim();
	}

	#trim(): void {
		const excess = this.#items.length - this.#cap;
		if (excess > 0) {
			this.#items.splice(0, excess);
		}
	}
}
