import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { type DataColumn, DataTable, type DataTableProps } from "./DataTable";
import { ListToolbar } from "./ListToolbar";
import { Pagination } from "./Pagination";

interface Row {
	id: string;
	name: string;
	players: number;
}

const COLUMNS: DataColumn<Row>[] = [
	{ id: "name", header: "Name", sortField: "name", primary: true, cell: (row) => row.name },
	{ id: "players", header: "Players", sortField: "players", align: "end", cell: (row) => row.players },
];

const ROWS: Row[] = [
	{ id: "a", name: "Alpha", players: 3 },
	{ id: "b", name: "Bravo", players: 5 },
];

function table(props: Partial<DataTableProps<Row>> = {}) {
	return (
		<DataTable<Row>
			label="Profiles"
			columns={COLUMNS}
			rows={ROWS}
			rowKey={(row) => row.id}
			empty={<p>Nothing yet</p>}
			viewKey="v1"
			sort={{ field: "name", dir: "asc" }}
			{...props}
		/>
	);
}

function narrow(matches: boolean) {
	const original = window.matchMedia;
	window.matchMedia = (query: string) => ({ ...original(query), matches }) as MediaQueryList;
	return () => {
		window.matchMedia = original;
	};
}

describe("DataTable", () => {
	it("renders sortable headers with aria-sort and reports sort clicks", async () => {
		const onSort = vi.fn();
		render(table({ onSort }));
		expect(screen.getByRole("columnheader", { name: /Name/ })).toHaveAttribute("aria-sort", "ascending");
		expect(screen.getByRole("columnheader", { name: /Players/ })).toHaveAttribute("aria-sort", "none");
		await userEvent.setup().click(screen.getByRole("button", { name: "Players" }));
		expect(onSort).toHaveBeenCalledWith("players");
		expect(await axeViolations()).toEqual([]);
	});

	it("shows a loading state, then rows", () => {
		const { rerender } = render(table({ rows: undefined, loading: true }));
		expect(document.querySelector("[aria-busy='true']")).not.toBeNull();
		expect(screen.queryByText("Alpha")).toBeNull();
		rerender(table());
		expect(screen.getAllByRole("row")).toHaveLength(3);
		expect(document.querySelector("[aria-busy='true']")).toBeNull();
	});

	it("shows the error with a retry action", async () => {
		const onRetry = vi.fn();
		render(table({ rows: undefined, error: { message: "Server unreachable", requestId: "req-1" }, onRetry }));
		expect(screen.getByRole("alert")).toHaveTextContent("Server unreachable");
		await userEvent.setup().click(screen.getByRole("button", { name: "Retry" }));
		expect(onRetry).toHaveBeenCalled();
	});

	it("tells an empty list from no results and offers Clear filters", async () => {
		const onClear = vi.fn();
		const { rerender } = render(table({ rows: [] }));
		expect(screen.getByText("Nothing yet")).toBeInTheDocument();
		rerender(table({ rows: [], filtered: true, onClearFilters: onClear }));
		expect(screen.getByRole("heading", { name: "No results" })).toBeInTheDocument();
		await userEvent.setup().click(screen.getByRole("button", { name: "Clear filters" }));
		expect(onClear).toHaveBeenCalled();
	});

	it("holds rows under the pointer and offers an updates pill", async () => {
		const user = userEvent.setup();
		const { rerender } = render(table());
		await user.hover(screen.getByRole("table"));
		rerender(table({ rows: [ROWS[1] as Row, { id: "a", name: "Alpha", players: 9 }, { id: "c", name: "Charlie", players: 1 }] }));
		const body = within(screen.getByRole("table"));
		expect(body.getAllByRole("row")[1]).toHaveTextContent("Alpha");
		expect(body.queryByText("Charlie")).toBeNull();
		const pill = screen.getByRole("button", { name: "2 updated - show" });
		await user.click(pill);
		expect(body.getAllByRole("row")[1]).toHaveTextContent("Bravo");
		expect(body.getByText("Charlie")).toBeInTheDocument();
	});

	it("applies new rows at once when the view changes under the pointer", async () => {
		const user = userEvent.setup();
		const { rerender } = render(table());
		await user.hover(screen.getByRole("table"));
		rerender(table({ rows: [ROWS[1] as Row], viewKey: "v2" }));
		expect(screen.queryByText("Alpha")).toBeNull();
		expect(screen.queryByRole("button", { name: /updated/ })).toBeNull();
	});

	it("applies updates at once when the pointer is elsewhere", () => {
		const { rerender } = render(table());
		rerender(table({ rows: [ROWS[1] as Row] }));
		expect(screen.queryByText("Alpha")).toBeNull();
	});

	it("switches to a card list under 768px", () => {
		const restore = narrow(true);
		render(table());
		expect(screen.queryByRole("table")).toBeNull();
		const cards = within(screen.getByRole("list", { name: "Profiles" })).getAllByRole("listitem");
		expect(cards).toHaveLength(2);
		expect(cards[0]).toHaveTextContent("Alpha");
		expect(cards[0]).toHaveTextContent("Players");
		restore();
	});

	it("persists the density choice", async () => {
		localStorage.clear();
		render(table());
		await userEvent.setup().click(screen.getByRole("button", { name: "Comfortable rows" }));
		expect(localStorage.getItem("gw.table-density")).toBe("comfortable");
	});
});

describe("Pagination and ListToolbar", () => {
	it("shows the range and disables the ends", async () => {
		const onPage = vi.fn();
		render(<Pagination page={1} perPage={10} total={25} onPageChange={onPage} />);
		expect(screen.getByText("1-10 of 25")).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Previous page" })).toBeDisabled();
		await userEvent.setup().click(screen.getByRole("button", { name: "Next page" }));
		expect(onPage).toHaveBeenCalledWith(2);
	});

	it("reports typing and toggles filter chips", async () => {
		const user = userEvent.setup();
		const onText = vi.fn();
		const onFilter = vi.fn();
		render(
			<ListToolbar
				text=""
				onTextChange={onText}
				onFilterChange={onFilter}
				filters={[
					{
						key: "game",
						label: "Game",
						value: "valheim",
						options: [
							{ value: "valheim", label: "Valheim" },
							{ value: "conan", label: "Conan" },
						],
					},
				]}
			/>,
		);
		await user.type(screen.getByRole("searchbox", { name: "Search" }), "c");
		expect(onText).toHaveBeenCalledWith("c");
		await user.click(screen.getByRole("button", { name: "Valheim" }));
		expect(onFilter).toHaveBeenCalledWith("game", undefined);
		await user.click(screen.getByRole("button", { name: "Conan" }));
		expect(onFilter).toHaveBeenCalledWith("game", "conan");
		expect(await axeViolations()).toEqual([]);
	});
});
