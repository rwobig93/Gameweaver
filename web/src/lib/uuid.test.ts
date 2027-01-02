import { randomUuid } from "./uuid";

const VERSION_4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

describe("randomUuid", () => {
	afterEach(() => vi.restoreAllMocks());

	it("needs no secure context", () => {
		vi.spyOn(crypto, "randomUUID").mockImplementation(() => {
			throw new TypeError("crypto.randomUUID is not a function");
		});
		expect(randomUuid()).toMatch(VERSION_4);
	});

	it("does not repeat", () => {
		expect(new Set(Array.from({ length: 1000 }, randomUuid)).size).toBe(1000);
	});

	it.each([
		[0x00, "00000000-0000-4000-8000-000000000000"],
		[0xff, "ffffffff-ffff-4fff-bfff-ffffffffffff"],
	])("sets the version and variant bits over bytes of %i", (fill, expected) => {
		vi.spyOn(crypto, "getRandomValues").mockImplementation((array) => {
			new Uint8Array((array as Uint8Array).buffer).fill(fill);
			return array;
		});
		expect(randomUuid()).toBe(expected);
	});
});
