import { cleanReturnTo } from "./returnTo";

describe("cleanReturnTo", () => {
	it.each(["/", "/servers", "/servers/1?tab=files#top"])("keeps the relative path %s", (path) => {
		expect(cleanReturnTo(path)).toBe(path);
	});

	it.each(["//evil.example", "https://evil.example/", "/\\evil.example", "/a b", "/a\tb", "/api/v1/session", "javascript:alert(1)", "", undefined, 3])(
		"replaces %s with the root",
		(value) => {
			expect(cleanReturnTo(value)).toBe("/");
		},
	);

	it("refuses very long paths", () => {
		expect(cleanReturnTo(`/${"a".repeat(3000)}`)).toBe("/");
	});
});
