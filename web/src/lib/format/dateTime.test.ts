import { DateTimeFormatter } from "./dateTime";

const INSTANT = "2026-12-19T23:30:00Z";

describe("DateTimeFormatter", () => {
	it("formats in the chosen zone", () => {
		const format = new DateTimeFormatter();
		format.setTimeZone("Pacific/Auckland");
		expect(format.date(INSTANT)).toBe(new Date(INSTANT).toLocaleDateString(undefined, { timeZone: "Pacific/Auckland" }));
		expect(format.date(INSTANT)).not.toBe(new Date(INSTANT).toLocaleDateString(undefined, { timeZone: "Pacific/Pago_Pago" }));
		expect(format.dateTime(INSTANT)).toContain(new Date(INSTANT).toLocaleTimeString(undefined, { timeZone: "Pacific/Auckland" }));
		expect(format.timeZone).toBe("Pacific/Auckland");
	});

	it("moves a time across midnight between zones", () => {
		const east = new DateTimeFormatter();
		const west = new DateTimeFormatter();
		east.setTimeZone("Pacific/Auckland");
		west.setTimeZone("Pacific/Pago_Pago");
		expect(east.date(INSTANT)).not.toBe(west.date(INSTANT));
	});

	it("falls back to the browser zone for no zone or an unknown name", () => {
		const format = new DateTimeFormatter();
		const browser = Intl.DateTimeFormat().resolvedOptions().timeZone;
		format.setTimeZone("Not/AZone");
		expect(format.timeZone).toBe(browser);
		format.setTimeZone("Pacific/Auckland");
		format.setTimeZone(null);
		expect(format.timeZone).toBe(browser);
		expect(format.dateTime(INSTANT)).toBe(new Date(INSTANT).toLocaleString());
	});

	it("returns an unreadable value unchanged", () => {
		expect(new DateTimeFormatter().dateTime("later")).toBe("later");
	});

	it("applies explicit fields in the zone", () => {
		const format = new DateTimeFormatter();
		format.setTimeZone("UTC");
		expect(format.time(INSTANT, { hour: "2-digit", minute: "2-digit", hour12: false })).toBe("23:30");
		expect(format.custom(INSTANT, { hour: "2-digit", minute: "2-digit", hour12: false })).toContain("23:30");
	});
});
