const CHUNK_ERROR = /dynamically imported module|importing a module script failed|loading chunk .* failed|unable to preload/i;

/** Reloads the page once per build when a lazy route chunk is gone after a server update. */
export class ChunkReloadGuard {
	readonly #key: string;
	readonly #storage: Pick<Storage, "getItem" | "setItem">;
	readonly #reload: () => void;

	public constructor(buildId: string, storage: Pick<Storage, "getItem" | "setItem">, reload: () => void) {
		this.#key = `gw.chunk-reload.${buildId}`;
		this.#storage = storage;
		this.#reload = reload;
	}

	public static isChunkError(error: unknown): boolean {
		return error instanceof Error && CHUNK_ERROR.test(`${error.name} ${error.message}`);
	}

	/** True while this build has not reloaded for a chunk failure yet. */
	public canReload(): boolean {
		try {
			return this.#storage.getItem(this.#key) === null;
		} catch {
			return false;
		}
	}

	public reload(): void {
		try {
			if (this.#storage.getItem(this.#key) !== null) {
				return;
			}
			this.#storage.setItem(this.#key, "1");
		} catch {
			return;
		}
		this.#reload();
	}
}
