import { durationOf, outcomeTone } from "./format";

describe("durationOf", () => {
	it("formats short and long runs", () => {
		const at = (end: string) => ({ started_at: "2026-12-20T10:00:00.000Z", finished_at: end });
		expect(durationOf(at("2026-12-20T10:00:00.250Z"))).toBe("250 ms");
		expect(durationOf(at("2026-12-20T10:00:12.000Z"))).toBe("12 s");
		expect(durationOf(at("2026-12-20T10:05:00.000Z"))).toBe("5 min");
	});

	it("has no duration while running or for impossible times", () => {
		expect(durationOf({ started_at: "2026-12-20T10:00:00Z", finished_at: null })).toBe("-");
		expect(durationOf({ started_at: "2026-12-20T10:00:00Z", finished_at: "2026-12-20T09:00:00Z" })).toBe("-");
	});
});

describe("outcomeTone", () => {
	it("marks failures and in-progress runs", () => {
		expect(outcomeTone("success")).toBe("success");
		expect(outcomeTone("running")).toBe("info");
		expect(outcomeTone("failed")).toBe("error");
		expect(outcomeTone("cancelled")).toBe("warning");
	});
});
