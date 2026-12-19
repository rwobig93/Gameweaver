import { z } from "zod";
import { listSearchSchema } from "./listSearchSchema";

const schema = listSearchSchema({ sorts: ["name", "created"], filters: { game: z.enum(["valheim", "conan"]) } });

describe("listSearchSchema", () => {
	it("returns the defaults for an empty search", () => {
		expect(schema.parse({})).toEqual({ q: "", sort: "name", dir: "asc", page: 1, per_page: 50 });
	});

	it("falls back to defaults for invalid values instead of throwing", () => {
		expect(schema.parse({ page: "abc", per_page: -4, sort: "nope", dir: "sideways", q: { a: 1 }, game: "tetris" })).toEqual({
			q: "",
			sort: "name",
			dir: "asc",
			page: 1,
			per_page: 50,
		});
	});

	it("coerces numeric strings, caps per_page and keeps valid values", () => {
		expect(schema.parse({ page: "3", per_page: "5000", sort: "created", dir: "desc", q: " conan ", game: "valheim" })).toEqual({
			q: "conan",
			sort: "created",
			dir: "desc",
			page: 3,
			per_page: 200,
			game: "valheim",
		});
	});

	it("reads a number as search text", () => {
		expect(schema.parse({ q: 2024 }).q).toBe("2024");
	});

	it("rejects filters that shadow a base key", () => {
		expect(() => listSearchSchema({ sorts: ["a"], filters: { page: z.string() } })).toThrow("reserved");
	});
});
