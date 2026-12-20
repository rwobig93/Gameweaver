import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { sessionClient } from "@/features/shell/session";
import { HostPicker } from "@/features/wizard/HostPicker";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { type CurrencyStatement, currencyApi, type LedgerEntry } from "./api";
import { BalanceBadge, CurrencyPage, GameCostField, LedgerTable } from "./index";

function entry(over: Partial<LedgerEntry> = {}): LedgerEntry {
	return {
		id: "e1",
		at: "2030-01-02T04:00:00Z",
		kind: "create",
		entity_type: "server",
		entity_id: "s1",
		amount: -2,
		refund_of: null,
		note: "created server Alpha",
		...over,
	};
}

function statement(over: Partial<CurrencyStatement> = {}): CurrencyStatement {
	return { enabled: true, name: "Server Tokens", balance: 1, total: 1, entries: [entry()], ...over };
}

afterEach(() => {
	vi.restoreAllMocks();
});

describe("currency", () => {
	it("shows the balance in a badge that links to the history", async () => {
		vi.spyOn(currencyApi, "statement").mockResolvedValue(statement());
		await renderWithApp(<BalanceBadge />);
		const link = await screen.findByRole("link", { name: /Server Tokens: 1/ });
		expect(link).toHaveAttribute("href", "/account/currency");
	});

	it("renders nothing while the currency is off", async () => {
		const spy = vi.spyOn(currencyApi, "statement").mockResolvedValue(statement({ enabled: false, balance: 0, total: 0, entries: [] }));
		await renderWithApp(<BalanceBadge />);
		await waitFor(() => expect(spy).toHaveBeenCalled());
		expect(screen.queryByRole("link")).not.toBeInTheDocument();
	});

	it("lists the ledger with signed amounts", async () => {
		vi.spyOn(currencyApi, "statement").mockResolvedValue(
			statement({ total: 2, entries: [entry({ id: "e2", kind: "delete_refund", amount: 2, note: "" }), entry()] }),
		);
		const { container } = await renderWithApp(<CurrencyPage />);
		expect(await screen.findByRole("rowheader", { name: "Server deleted, refunded" })).toBeInTheDocument();
		expect(screen.getByText("+2")).toBeInTheDocument();
		expect(screen.getByText("-2")).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("says so when the currency is off", async () => {
		vi.spyOn(currencyApi, "statement").mockResolvedValue(statement({ enabled: false, entries: [], total: 0 }));
		await renderWithApp(<CurrencyPage />);
		expect(await screen.findByText("Currency is off")).toBeInTheDocument();
	});

	it("explains an empty ledger", async () => {
		await renderWithApp(<LedgerTable entries={[]} name="Credits" />);
		expect(screen.getByText("No transactions yet")).toBeInTheDocument();
	});

	it("keeps the cost field out of reach of a bad number", async () => {
		vi.spyOn(currencyApi, "statement").mockResolvedValue(statement());
		vi.spyOn(currencyApi, "gameCost").mockResolvedValue({ game_id: "g1", cost: 1 });
		const save = vi.spyOn(currencyApi, "setGameCost").mockResolvedValue({ game_id: "g1", cost: 3 });
		vi.spyOn(sessionClient, "load").mockResolvedValue(fakeSession({ admin: true }));
		await renderWithApp(<GameCostField gameId="g1" />);
		const field = await screen.findByLabelText(/Cost of one server/);
		await userEvent.clear(field);
		await userEvent.type(field, "1000001");
		expect(screen.getByRole("button", { name: "Save cost" })).toBeDisabled();
		await userEvent.clear(field);
		await userEvent.type(field, "3");
		await userEvent.click(screen.getByRole("button", { name: "Save cost" }));
		await waitFor(() => expect(save).toHaveBeenCalledWith("g1", 3));
	});

	it("blocks a host the balance cannot pay for and says what it costs", async () => {
		const hosts = [
			{ id: "h1", name: "Alpha", os: "linux", status: "online", eligible: true, reason: null, cost: 2, affordable: true },
			{ id: "h2", name: "Beta", os: "linux", status: "online", eligible: true, reason: null, cost: 5, affordable: false },
		];
		await renderWithApp(<HostPicker hosts={hosts} currencyName="Credits" value="" errorId="e" onValueChange={() => undefined} />);
		expect(screen.getByRole("radio", { name: /Alpha/ })).toBeEnabled();
		expect(screen.getByText("Costs 2 Credits")).toBeInTheDocument();
		expect(screen.getByRole("radio", { name: /Beta/ })).toBeDisabled();
		expect(screen.getByText("Not enough Credits: a server costs 5 here")).toBeInTheDocument();
	});
});
