import { dateTimeFormat } from "@/lib/format/dateTime";
import { applyDisplay } from "./AccountPreferencesSync";

afterEach(() => {
	dateTimeFormat.setTimeZone(null);
	delete document.documentElement.dataset.density;
});

describe("applyDisplay", () => {
	it("sets the density on the document and the zone dates are shown in", () => {
		applyDisplay({ density: "compact", timezone: "Pacific/Auckland" });
		expect(document.documentElement.dataset.density).toBe("compact");
		expect(dateTimeFormat.timeZone).toBe("Pacific/Auckland");
	});

	it("falls back to comfortable spacing and the browser zone", () => {
		applyDisplay({ density: "compact", timezone: "Pacific/Auckland" });
		applyDisplay({ density: "huge", timezone: null });
		expect(document.documentElement.dataset.density).toBe("comfortable");
		expect(dateTimeFormat.timeZone).toBe(Intl.DateTimeFormat().resolvedOptions().timeZone);
	});
});
