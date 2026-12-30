import { beforeEach, describe, expect, it } from "vitest";
import { EMPTY_VALUES } from "./schema";
import { DraftStore } from "./useDraft";

describe("DraftStore", () => {
	beforeEach(() => sessionStorage.clear());

	it("restores the step and values but never a password", () => {
		const secret = crypto.randomUUID();
		const store = new DraftStore("u1");
		store.save("access", { ...EMPTY_VALUES, name: "Alpha", password: secret, adminPassword: secret, rconPassword: secret, gameToken: secret });
		expect(JSON.stringify({ ...sessionStorage })).not.toContain(secret);
		const loaded = store.load();
		expect(loaded?.step).toBe("access");
		expect(loaded?.values.name).toBe("Alpha");
		expect(loaded?.values).not.toHaveProperty("password");
	});

	it("keeps one draft per user and clears it", () => {
		new DraftStore("u1").save("host", { ...EMPTY_VALUES, name: "One" });
		expect(new DraftStore("u2").load()).toBeNull();
		new DraftStore("u1").clear();
		expect(new DraftStore("u1").load()).toBeNull();
	});

	it("ignores a damaged draft", () => {
		sessionStorage.setItem("gw.create-server.draft.u1", "{not json");
		expect(new DraftStore("u1").load()).toBeNull();
	});
});
