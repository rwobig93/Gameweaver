import type { AuditEvent } from "./api";
import { auditQuery, dayBoundary } from "./api";
import { auditCsv, csvField } from "./csv";
import { changesOf } from "./EventDetail";
import { auditSearchSchema, cleanSearch } from "./search";

function event(overrides: Partial<AuditEvent> = {}): AuditEvent {
	return {
		id: "e1",
		at: "2026-12-20T10:00:00.000Z",
		actor_type: "user",
		actor_id: "u1",
		actor_display: "ada",
		action: "role.assign",
		target_type: "user",
		target_id: "u2",
		outcome: "success",
		ip: "192.0.2.1",
		request_id: "req-1",
		summary: "role Viewer",
		changes: null,
		...overrides,
	};
}

describe("csvField", () => {
	it("prefixes formula starters so a spreadsheet reads them as text", () => {
		for (const start of ["=1+1", "+1", "-1", "@SUM(A1)", "\tcmd", "\rcmd"]) {
			expect(csvField(start).replace(/^"/, "")).toMatch(/^'/);
		}
	});

	it("quotes fields with separators, quotes or line breaks", () => {
		expect(csvField('say "hi", ok')).toBe('"say ""hi"", ok"');
		expect(csvField("a\nb")).toBe('"a\nb"');
		expect(csvField("plain")).toBe("plain");
		expect(csvField(null)).toBe("");
	});

	it("keeps a quoted formula starter safe", () => {
		expect(csvField('=HYPERLINK("x","y")')).toBe(`"'=HYPERLINK(""x"",""y"")"`);
	});
});

describe("auditCsv", () => {
	it("writes a header and one escaped row per event", () => {
		const csv = auditCsv([event({ actor_display: "=cmd|' /C calc'!A0", summary: "a,b" })]);
		const [header, row] = csv.split("\r\n");
		expect(header).toBe("at,actor_display,actor_type,actor_id,action,target_type,target_id,outcome,ip,request_id,summary");
		expect(row).toContain("'=cmd|' /C calc'!A0");
		expect(row).toContain('"a,b"');
		expect(csv.endsWith("\r\n")).toBe(true);
	});
});

describe("audit queries", () => {
	it("turns days into UTC boundaries, the end day being inclusive", () => {
		expect(dayBoundary("2026-12-20")).toBe("2026-12-20T00:00:00Z");
		expect(dayBoundary("2026-12-20", 1)).toBe("2026-12-21T00:00:00Z");
		expect(dayBoundary("yesterday")).toBeUndefined();
		expect(dayBoundary(undefined)).toBeUndefined();
	});

	it("sends only the filters that are set", () => {
		expect(auditQuery({ action: "role.assign", from: "2026-12-01", to: "2026-12-02", actor: "" }, "cur", 50)).toEqual({
			limit: 50,
			action: "role.assign",
			from: "2026-12-01T00:00:00Z",
			to: "2026-12-03T00:00:00Z",
			cursor: "cur",
		});
	});
});

describe("audit search", () => {
	it("keeps valid values and drops invalid ones", () => {
		expect(auditSearchSchema.parse({ action: "user.disable", outcome: "denied", from: "2026-12-01", to: "soon" })).toMatchObject({
			action: "user.disable",
			outcome: "denied",
			from: "2026-12-01",
			to: undefined,
		});
		expect(auditSearchSchema.parse({ outcome: "weird" }).outcome).toBeUndefined();
	});

	it("leaves empty values out of the URL", () => {
		expect(cleanSearch({ action: "a", actor: "", outcome: undefined })).toEqual({ action: "a" });
	});
});

describe("changesOf", () => {
	it("lists the before and after of each field", () => {
		expect(changesOf(event({ changes: { name: { before: "a", after: "b" } } as never }))).toEqual([{ field: "name", before: "a", after: "b" }]);
	});

	it("shows nothing when no changes were recorded", () => {
		expect(changesOf(event())).toEqual([]);
		expect(changesOf(event({ changes: ["x"] as never }))).toEqual([]);
	});
});
