/** Runs an action at once, then at most once per interval: the calls made in between are answered by one run at its end. */
export class Throttle {
	readonly #action: () => void;
	readonly #interval: number;
	#timer: number | undefined;
	#pending = false;

	public constructor(action: () => void, interval: number) {
		this.#action = action;
		this.#interval = interval;
	}

	public run(): void {
		if (this.#timer !== undefined) {
			this.#pending = true;
			return;
		}
		this.#action();
		this.#timer = window.setTimeout(() => {
			this.#timer = undefined;
			if (this.#pending) {
				this.#pending = false;
				this.run();
			}
		}, this.#interval);
	}

	public cancel(): void {
		window.clearTimeout(this.#timer);
		this.#timer = undefined;
		this.#pending = false;
	}
}
