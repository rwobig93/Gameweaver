import { indexedToBase, MAX_LINE_LENGTH, parseAnsi, plainText, stripUnsafe } from "./ansi";

describe("parseAnsi", () => {
	it("returns one unstyled span for plain text", () => {
		expect(parseAnsi("hello")).toEqual([{ text: "hello", classes: [] }]);
	});

	it("maps 16 colours, bold and underline", () => {
		expect(parseAnsi("\u001b[1;31mred\u001b[0m plain \u001b[4;92mgreen\u001b[24m!")).toEqual([
			{ text: "red", classes: ["fg-1", "bold"] },
			{ text: " plain ", classes: [] },
			{ text: "green", classes: ["fg-10", "underline"] },
			{ text: "!", classes: ["fg-10"] },
		]);
	});

	it("maps background colours and resets with an empty parameter list", () => {
		expect(parseAnsi("\u001b[44mblue\u001b[m x")).toEqual([
			{ text: "blue", classes: ["bg-4"] },
			{ text: " x", classes: [] },
		]);
	});

	it("folds 256 colours and truecolour onto the base tokens", () => {
		expect(parseAnsi("\u001b[38;5;9mA")).toEqual([{ text: "A", classes: ["fg-9"] }]);
		expect(indexedToBase(196)).toBe(9);
		expect(indexedToBase(232)).toBe(0);
		expect(parseAnsi("\u001b[38;2;250;0;0mA")[0]?.classes).toEqual(["fg-9"]);
		expect(parseAnsi("\u001b[48;5;21mA")[0]?.classes).toEqual(["bg-4"]);
	});

	it("drops other escape sequences", () => {
		expect(plainText("a\u001b[2Jb\u001b[10;5Hc\u001b]0;title\u0007d\u001b]8;;http://x\u001b\\e\u001bMf")).toBe("abcdef");
	});

	it("strips C0, C1 and bidi override characters", () => {
		expect(plainText("a\u0000b\u0007c\u001fd\u007fe\u009bf‮g⁦h")).toBe("abcdefgh");
		expect(stripUnsafe("x‮y‏z")).toBe("xyz");
		expect(plainText("a\tb")).toBe("a\tb");
	});

	it("keeps markup as literal text", () => {
		expect(parseAnsi("<script>alert(1)</script>")).toEqual([{ text: "<script>alert(1)</script>", classes: [] }]);
	});

	it("caps the line length", () => {
		const text = plainText("x".repeat(MAX_LINE_LENGTH + 50));
		expect(text.length).toBe(MAX_LINE_LENGTH + 1);
		expect(text.endsWith("…")).toBe(true);
	});

	it("survives an unterminated escape", () => {
		expect(plainText("ok\u001b[31")).toBe("ok");
		expect(plainText("ok\u001b")).toBe("ok");
	});
});
