import { BUFFER_CAP, ConsoleBuffer, type RawLine } from "./buffer";
import { CommandHistory } from "./history";

const line = (text: string): RawLine => ({ at: 1, stream: "stdout", text });

describe("ConsoleBuffer", () => {
	it("keeps the buffer at the cap under 50k incoming lines", () => {
		const buffer = new ConsoleBuffer();
		for (let first = 1; first <= 50_000; first += 100) {
			buffer.append(
				first,
				Array.from({ length: 100 }, (_, i) => line(`line ${first + i}`)),
			);
		}
		expect(buffer.size).toBe(BUFFER_CAP);
		expect(buffer.total).toBe(50_000);
		const items = buffer.snapshot();
		expect(items[0]).toMatchObject({ seq: 40_001 });
		expect(items[items.length - 1]).toMatchObject({ seq: 50_000, text: "line 50000" });
	});

	it("ignores lines it already has", () => {
		const buffer = new ConsoleBuffer();
		buffer.append(1, [line("a"), line("b")]);
		expect(buffer.append(2, [line("b"), line("c")])).toBe(1);
		expect(buffer.snapshot().map((item) => item.id)).toEqual(["l1", "l2", "l3"]);
	});

	it("orders gaps between lines and merges a snapshot with newer live lines", () => {
		const buffer = new ConsoleBuffer();
		buffer.append(5, [line("live5"), line("live6")]);
		buffer.replace(
			[
				{ kind: "line", id: "l3", seq: 3, at: 1, stream: "stdout", text: "old3" },
				{ kind: "line", id: "l4", seq: 4, at: 1, stream: "stdout", text: "old4" },
				{ kind: "gap", id: "g3", afterSeq: 3, lost: 2 },
			],
			4,
		);
		expect(buffer.snapshot().map((item) => item.id)).toEqual(["l3", "g3", "l4", "l5", "l6"]);
	});

	it("drops history when line numbers restart", () => {
		const buffer = new ConsoleBuffer();
		buffer.append(1, [line("a")]);
		buffer.replace([{ kind: "line", id: "l1", seq: 1, at: 2, stream: "stdout", text: "new" }], 1, true);
		expect(buffer.snapshot()).toHaveLength(1);
	});
});

describe("CommandHistory", () => {
	it("walks back and forward and restores the draft", () => {
		const history = new CommandHistory();
		history.push("one");
		history.push("two");
		history.push("two");
		expect(history.entries).toEqual(["one", "two"]);
		expect(history.previous("draft")).toBe("two");
		expect(history.previous("x")).toBe("one");
		expect(history.previous("x")).toBe("one");
		expect(history.next()).toBe("two");
		expect(history.next()).toBe("draft");
		expect(history.next()).toBeNull();
	});
});
