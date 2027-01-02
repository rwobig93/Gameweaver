import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { renderWithApp } from "@/test/renderApp";
import { type IpRuleListing, type IpRuleView, ipRulesApi, LOCKS_OUT_CALLER } from "./api";
import { IpRulesPage } from "./IpRulesPage";
import { activeAutoBlocks, filterRules, NO_FILTERS } from "./rules";

function rule(overrides: Partial<IpRuleView> = {}): IpRuleView {
	return {
		id: "r1",
		cidr: "198.51.100.0/24",
		action: "deny",
		source: "manual",
		reason: "",
		expires_at: null,
		created_by: "u1",
		created_by_name: "ada",
		created_at: "2026-12-01T00:00:00Z",
		hits: 3,
		active: true,
		...overrides,
	} as IpRuleView;
}

function listing(rules: IpRuleView[], overrides: Partial<IpRuleListing> = {}): IpRuleListing {
	return {
		rules,
		enabled: true,
		allowlist_mode: false,
		your_ip: "192.0.2.10",
		your_ip_local: false,
		local_bypassed_last_hour: 0,
		...overrides,
	} as IpRuleListing;
}

const LOCKOUT = new ApiError(409, LOCKS_OUT_CALLER, "this change would block your own address 192.0.2.10 because no allow rule would cover it", "req-1");

describe("IP rule filters", () => {
	const rules = [
		rule(),
		rule({ id: "r2", action: "allow", cidr: "192.0.2.0/24" }),
		rule({ id: "r3", source: "auto", cidr: "203.0.113.9/32", expires_at: "2026-12-02T00:00:00Z" }),
		rule({ id: "r4", source: "auto", cidr: "203.0.113.8/32", expires_at: "2026-12-01T00:00:00Z", active: false }),
	];

	it("filters by action, source and status", () => {
		expect(filterRules(rules, NO_FILTERS)).toHaveLength(4);
		expect(filterRules(rules, { ...NO_FILTERS, action: "allow" }).map((r) => r.id)).toEqual(["r2"]);
		expect(filterRules(rules, { ...NO_FILTERS, source: "auto", status: "active" }).map((r) => r.id)).toEqual(["r3"]);
		expect(filterRules(rules, { ...NO_FILTERS, status: "expired" }).map((r) => r.id)).toEqual(["r4"]);
		expect(filterRules(rules, { ...NO_FILTERS, text: "  " })).toHaveLength(4);
		expect(filterRules(rules, { ...NO_FILTERS, text: (rules[1]?.cidr ?? "").toUpperCase() }).map((r) => r.id)).toContain("r2");
		expect(filterRules(rules, { ...NO_FILTERS, text: "no-such-rule" })).toHaveLength(0);
	});

	it("lists only automatic blocks still in force", () => {
		expect(activeAutoBlocks(rules).map((r) => r.id)).toEqual(["r3"]);
	});
});

describe("IpRulesPage", () => {
	it("shows the caller's address, the rules and the automatic blocks", async () => {
		vi.spyOn(ipRulesApi, "list").mockResolvedValue(
			listing([rule(), rule({ id: "r3", source: "auto", cidr: "203.0.113.9/32", expires_at: "2030-01-01T00:00:00Z" })], { allowlist_mode: true }),
		);
		await renderWithApp(<IpRulesPage />);
		expect(await screen.findByText("192.0.2.10")).toBeInTheDocument();
		expect(screen.getByText("Allowlist mode")).toBeInTheDocument();
		const blocks = screen.getByRole("list", { name: "Blocked addresses" });
		expect(within(blocks).getByText("203.0.113.9/32")).toBeInTheDocument();
	});

	it("counts requests from this host that bypassed the rules, only while rules exist", async () => {
		const list = vi.spyOn(ipRulesApi, "list").mockResolvedValue(listing([rule()], { local_bypassed_last_hour: 42 }));
		const { unmount } = await renderWithApp(<IpRulesPage />);
		expect(await screen.findByText(/42 requests from this host bypassed the rules in the last hour/)).toBeInTheDocument();
		unmount();
		list.mockResolvedValue(listing([], { local_bypassed_last_hour: 42 }));
		await renderWithApp(<IpRulesPage />);
		expect(await screen.findByText("192.0.2.10")).toBeInTheDocument();
		expect(screen.queryByText(/bypassed the rules/)).not.toBeInTheDocument();
	});

	it("warns before an allow rule that excludes the admin's own address and adds it only when confirmed", async () => {
		vi.spyOn(ipRulesApi, "list").mockResolvedValue(listing([]));
		const create = vi
			.spyOn(ipRulesApi, "create")
			.mockRejectedValueOnce(LOCKOUT)
			.mockResolvedValueOnce(rule({ action: "allow" }));
		await renderWithApp(<IpRulesPage />);
		await userEvent.click(await screen.findByRole("button", { name: "Add rule" }));
		const dialog = await screen.findByRole("dialog");
		await userEvent.type(within(dialog).getByLabelText("Address or range"), "198.51.100.0/24");
		await userEvent.click(within(dialog).getByRole("combobox", { name: "Action" }));
		await userEvent.click(await screen.findByRole("option", { name: "Allow" }));
		expect(within(dialog).getByText(/This turns on allowlist mode/)).toBeInTheDocument();
		await userEvent.click(within(dialog).getByRole("button", { name: "Add rule" }));

		const warning = await within(dialog).findByRole("alert");
		expect(warning).toHaveTextContent("This change would lock you out");
		expect(warning).toHaveTextContent("192.0.2.10");
		expect(warning).toHaveTextContent("gw-server ip-rules allow");
		expect(create).toHaveBeenLastCalledWith(expect.objectContaining({ cidr: "198.51.100.0/24", action: "allow", confirm_lockout: false }));

		await userEvent.click(within(dialog).getByRole("button", { name: "Add anyway and lose access" }));
		await waitFor(() => expect(create).toHaveBeenLastCalledWith(expect.objectContaining({ confirm_lockout: true })));
	});
});
