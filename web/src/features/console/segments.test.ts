import { safeHref, segmentText } from "./segments";

describe("segmentText", () => {
	it("returns the text whole without links or query", () => {
		expect(segmentText("plain", "")).toEqual([{ text: "plain" }]);
	});

	it("marks matches case-insensitively", () => {
		expect(segmentText("Error: error", "ERR")).toEqual([{ text: "Err", match: true }, { text: "or: " }, { text: "err", match: true }, { text: "or" }]);
	});

	it("links http and https and drops trailing punctuation", () => {
		expect(segmentText("see https://example.com/a?b=1. ok", "")).toEqual([
			{ text: "see " },
			{ text: "https://example.com/a?b=1", href: "https://example.com/a?b=1" },
			{ text: ". ok" },
		]);
	});

	it("never links other schemes", () => {
		expect(segmentText("javascript:alert(1) ftp://x", "")).toEqual([{ text: "javascript:alert(1) ftp://x" }]);
		expect(safeHref("javascript:alert(1)")).toBeNull();
	});
});
