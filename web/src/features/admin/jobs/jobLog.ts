import type { ConsoleItem } from "@/features/console/buffer";
import { Observable } from "@/lib/Observable";
import type { JobLogLevel } from "@/lib/protocol/gen/browser/JobLogLevel";
import type { JobLogLine } from "@/lib/protocol/gen/browser/JobLogLine";
import type { RunLog } from "./api";

/** Most lines kept for one run; the server stores fewer, so this only bounds the page if that changes. */
export const LOG_CAP = 2000;

export interface JobLogSnapshot {
	/** Lines in the order of their numbers. */
	lines: readonly JobLogLine[];
	/** Every number up to this one is either here or was left out by the server. */
	covered: number;
	/** The last read failed. */
	error: unknown;
}

const PREFIXES: Record<JobLogLevel, string> = { info: "", warning: "Warning: ", error: "Error: " };

/**
 * The log of one run, put together from REST reads and live events, which may repeat or skip lines. Lines are matched by
 * number; a number that is missing is read again, and one the server does not have either was left out.
 */
export class JobLog {
	public readonly state = new Observable<JobLogSnapshot>({ lines: [], covered: 0, error: null });
	readonly #read: (after: number) => Promise<RunLog>;
	readonly #lines = new Map<number, JobLogLine>();
	#covered = 0;
	#known = 0;
	#reading: Promise<void> | null = null;

	public constructor(read: (after: number) => Promise<RunLog>) {
		this.#read = read;
	}

	/** Takes live lines and reads what is missing before them. */
	public add(lines: readonly JobLogLine[]): void {
		this._take(lines);
		this._publish(this.state.value.error);
		if (this.#known > this.#covered) {
			void this.sync();
		}
	}

	/** The run has `total` lines by now. */
	public expect(total: number): void {
		this.#known = Math.max(this.#known, total);
		if (this.#known > this.#covered) {
			void this.sync();
		}
	}

	/** Reads after the last complete line until nothing new comes; calls during a read join it. */
	public sync(): Promise<void> {
		this.#reading ??= this._readAll().finally(() => {
			this.#reading = null;
		});
		return this.#reading;
	}

	private async _readAll(): Promise<void> {
		try {
			for (;;) {
				const before = this.#covered;
				const answer = await this.#read(before);
				this._take(answer.lines);
				// A number the answer skips is one the server left out
				this.#covered = Math.max(this.#covered, answer.lines.at(-1)?.seq ?? 0);
				this._advance();
				this._publish(null);
				if (this.#covered === before || !(answer.more || this.#known > this.#covered)) {
					return;
				}
			}
		} catch (error) {
			this._publish(error);
		}
	}

	private _take(lines: readonly JobLogLine[]): void {
		for (const line of lines) {
			this.#lines.set(line.seq, line);
			this.#known = Math.max(this.#known, line.seq);
		}
		this._advance();
	}

	private _advance(): void {
		while (this.#lines.has(this.#covered + 1)) {
			this.#covered += 1;
		}
	}

	private _publish(error: unknown): void {
		const lines = [...this.#lines.values()].sort((a, b) => a.seq - b.seq).slice(-LOG_CAP);
		this.state.set({ lines, covered: this.#covered, error });
	}

	/** The lines of `levels` as console items, with a marker wherever lines were left out. */
	public static items({ lines, covered }: JobLogSnapshot, levels: readonly JobLogLevel[]): ConsoleItem[] {
		const items: ConsoleItem[] = [];
		let previous = 0;
		for (const line of lines) {
			if (line.seq > previous + 1 && line.seq - 1 <= covered) {
				items.push({ kind: "gap", id: `g${previous}`, afterSeq: previous, lost: line.seq - previous - 1 });
			}
			previous = line.seq;
			if (levels.includes(line.level)) {
				items.push({
					kind: "line",
					id: `l${line.seq}`,
					seq: line.seq,
					at: Date.parse(line.at),
					stream: line.level === "error" ? "stderr" : "stdout",
					text: `${PREFIXES[line.level]}${line.text}`,
				});
			}
		}
		return items;
	}
}
