import { render, screen, within } from "@testing-library/react";
import type { AuditEvent } from "./api";
import { EventTable } from "./EventTable";

const EVENT: AuditEvent = {
	id: "e1",
	at: "2026-12-20T10:00:00.000Z",
	actor_type: "user",
	actor_id: "u1",
	actor_display: "ada",
	action: "role.assign",
	target_type: "user",
	target_id: "u2",
	outcome: "success",
	ip: null,
	request_id: null,
	summary: "role Viewer",
	changes: null,
};

function renderTable(events: AuditEvent[]) {
	const noop = () => undefined;
	render(<EventTable events={events} loading={false} error={null} onRetry={noop} onOpen={noop} viewKey="" filtered={false} onClearFilters={noop} />);
}

describe("EventTable", () => {
	it("shows the summary of each event and a dash when there is none", () => {
		renderTable([EVENT, { ...EVENT, id: "e2", action: "auth.logout", summary: "" }]);
		const table = screen.getByRole("table", { name: "Audit events" });
		expect(within(table).getByRole("columnheader", { name: "Summary" })).toBeInTheDocument();
		expect(within(table).getByRole("row", { name: /role\.assign/ })).toHaveTextContent("role Viewer");
		const bare = within(within(table).getByRole("row", { name: /auth\.logout/ })).getAllByRole("cell");
		expect(bare.map((cell) => cell.textContent)).toContain("-");
	});
});
