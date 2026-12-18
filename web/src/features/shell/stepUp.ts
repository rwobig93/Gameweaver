import { Observable } from "@/lib/Observable";

/** Coordinates the second-factor prompt: concurrent requests share one prompt and one answer. */
export class StepUpPrompt {
	readonly #open = new Observable<boolean>(false);
	#pending: Promise<boolean> | null = null;
	#settle: ((confirmed: boolean) => void) | null = null;

	public get open(): Observable<boolean> {
		return this.#open;
	}

	/** Opens the prompt; resolves true after the session was confirmed, false when the user gave up. */
	public readonly request = (): Promise<boolean> => {
		this.#pending ??= new Promise<boolean>((resolve) => {
			this.#settle = resolve;
		});
		this.#open.set(true);
		return this.#pending;
	};

	public resolve(confirmed: boolean): void {
		this.#settle?.(confirmed);
		this.#settle = null;
		this.#pending = null;
		this.#open.set(false);
	}
}

export const stepUpPrompt = new StepUpPrompt();
