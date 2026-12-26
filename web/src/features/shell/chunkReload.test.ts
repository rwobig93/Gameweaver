import { ChunkReloadGuard } from "./chunkReload";

function memoryStorage(): Pick<Storage, "getItem" | "setItem"> {
	const values = new Map<string, string>();
	return { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => void values.set(key, value) };
}

describe("ChunkReloadGuard", () => {
	it("recognizes chunk load failures", () => {
		expect(ChunkReloadGuard.isChunkError(new TypeError("Failed to fetch dynamically imported module: /assets/a.js"))).toBe(true);
		expect(ChunkReloadGuard.isChunkError(new Error("Importing a module script failed."))).toBe(true);
		expect(ChunkReloadGuard.isChunkError(new Error("Session expired"))).toBe(false);
		expect(ChunkReloadGuard.isChunkError("nope")).toBe(false);
	});

	it("reloads once per build", () => {
		const storage = memoryStorage();
		const reload = vi.fn();
		const first = new ChunkReloadGuard("b1", storage, reload);
		expect(first.canReload()).toBe(true);
		first.reload();
		first.reload();
		expect(reload).toHaveBeenCalledTimes(1);
		expect(new ChunkReloadGuard("b1", storage, reload).canReload()).toBe(false);
		expect(new ChunkReloadGuard("b2", storage, reload).canReload()).toBe(true);
	});

	it("does not reload when storage is unavailable", () => {
		const broken = {
			getItem: () => {
				throw new Error("denied");
			},
			setItem: () => undefined,
		};
		const reload = vi.fn();
		const guard = new ChunkReloadGuard("b1", broken, reload);
		expect(guard.canReload()).toBe(false);
		guard.reload();
		expect(reload).not.toHaveBeenCalled();
	});
});
