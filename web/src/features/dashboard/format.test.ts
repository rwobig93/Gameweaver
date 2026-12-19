import { formatDuration, percent, serverStatus } from "./format";

describe("dashboard format", () => {
	it("maps server states to the shared vocabulary", () => {
		expect(serverStatus("running")).toBe("ready");
		expect(serverStatus("failed")).toBe("error");
		expect(serverStatus("crashed")).toBe("crashed");
	});

	it.each([
		[10_000, "under a minute"],
		[7 * 60_000, "7 min"],
		[(5 * 60 + 12) * 60_000, "5 h 12 min"],
		[(3 * 24 + 4) * 3_600_000, "3 d 4 h"],
		[-5, "under a minute"],
	])("formats %d ms as %s", (ms, text) => {
		expect(formatDuration(ms)).toBe(text);
	});

	it("keeps gauge values within 0 to 100", () => {
		expect(percent(5, 10)).toBe(50);
		expect(percent(20, 10)).toBe(100);
		expect(percent(1, 0)).toBe(0);
	});
});
