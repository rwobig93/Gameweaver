/** In-memory command history with shell-style navigation. */
export class CommandHistory {
	readonly #limit: number;
	#entries: string[] = [];
	#cursor: number | null = null;
	#draft = "";

	public constructor(limit = 100) {
		this.#limit = limit;
	}

	public get entries(): readonly string[] {
		return this.#entries;
	}

	/** Records a sent command; repeating the previous one adds nothing. */
	public push(command: string): void {
		if (command !== "" && this.#entries[this.#entries.length - 1] !== command) {
			this.#entries.push(command);
			if (this.#entries.length > this.#limit) {
				this.#entries.shift();
			}
		}
		this.#cursor = null;
		this.#draft = "";
	}

	/** Steps back; `current` is remembered as the draft on the first step. Returns null when there is no older entry. */
	public previous(current: string): string | null {
		if (this.#entries.length === 0) {
			return null;
		}
		if (this.#cursor === null) {
			this.#draft = current;
			this.#cursor = this.#entries.length - 1;
		} else if (this.#cursor > 0) {
			this.#cursor -= 1;
		}
		return this.#entries[this.#cursor] ?? null;
	}

	/** Steps forward and returns the draft after the newest entry; null when not browsing. */
	public next(): string | null {
		if (this.#cursor === null) {
			return null;
		}
		if (this.#cursor >= this.#entries.length - 1) {
			this.#cursor = null;
			return this.#draft;
		}
		this.#cursor += 1;
		return this.#entries[this.#cursor] ?? null;
	}
}
