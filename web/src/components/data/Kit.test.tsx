import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type AnchorHTMLAttributes, createElement } from "react";
import { axeViolations } from "@/test/axe";
import { CardGrid } from "./CardGrid";
import { EntityCard } from "./EntityCard";
import { KeyValueList } from "./KeyValueList";
import { ListToolbar } from "./ListToolbar";
import { Pagination } from "./Pagination";
import { type SimpleColumn, SimpleTable } from "./SimpleTable";
import { StatTile } from "./StatTile";

interface Row {
	id: string;
	name: string;
	size: number;
}

const ROWS: Row[] = [{ id: "a", name: "world.zip", size: 12 }];
const COLUMNS: SimpleColumn<Row>[] = [
	{ id: "name", header: "Name", primary: true, cell: (row) => row.name },
	{ id: "size", header: "Size", align: "end", cell: (row) => row.size },
	{ id: "actions", header: "Actions", hideHeader: true, cell: (row) => <button type="button">Delete {row.name}</button> },
];

const original = window.matchMedia;
function narrow(): void {
	window.matchMedia = (query: string) => ({ ...original(query), matches: true }) as MediaQueryList;
}
afterEach(() => {
	window.matchMedia = original;
});

function table(rows: Row[] = ROWS, scroll = false) {
	return <SimpleTable caption="Backups" columns={COLUMNS} rows={rows} rowKey={(row) => row.id} scroll={scroll} />;
}

describe("SimpleTable", () => {
	it("is a named table with column and row headers", async () => {
		const user = userEvent.setup();
		render(table());
		const element = screen.getByRole("table", { name: "Backups" });
		expect(within(element).getByRole("columnheader", { name: "Actions" })).toBeInTheDocument();
		expect(within(element).getByRole("rowheader", { name: "world.zip" })).toBeInTheDocument();
		await user.tab();
		expect(screen.getByRole("button", { name: "Delete world.zip" })).toHaveFocus();
		expect(await axeViolations()).toEqual([]);
	});

	it("is a card list on narrow screens", async () => {
		narrow();
		render(table());
		expect(screen.queryByRole("table")).toBeNull();
		expect(within(screen.getByRole("list", { name: "Backups" })).getByText("12")).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
	});

	it("shows the empty text instead of a bare header", () => {
		render(table([]));
		expect(screen.getByText("Nothing to show")).toBeInTheDocument();
		expect(screen.queryByRole("table")).toBeNull();
	});

	it("lets the keyboard reach a scrolling table", async () => {
		const user = userEvent.setup();
		render(table(ROWS, true));
		await user.tab();
		expect(screen.getByRole("region", { name: "Backups, scrollable" })).toHaveFocus();
	});
});

describe("KeyValueList, StatTile, EntityCard and CardGrid", () => {
	it("pairs facts, lists figures and titles cards", async () => {
		render(
			<>
				<KeyValueList label="Details" items={[{ label: "Game", value: "Minecraft" }]} />
				<CardGrid size="tile" aria-label="Summary">
					<StatTile label="Running servers" value={4} detail="of 6" tone="success" />
					<StatTile label="Hosts" value={2} />
				</CardGrid>
				<EntityCard
					title={<a href="/servers/1">Survival</a>}
					subtitle="Minecraft"
					status={<span>Running</span>}
					alertState="running"
					media={<img src="/cover.png" alt="" />}
					actions={<button type="button">Stop</button>}
				/>
			</>,
		);
		expect(screen.getByRole("term")).toHaveTextContent("Game");
		expect(screen.getByRole("definition")).toHaveTextContent("Minecraft");
		expect(within(screen.getByRole("list", { name: "Summary" })).getAllByRole("listitem")).toHaveLength(2);
		const card = screen.getByRole("article");
		expect(within(card).getByRole("heading", { level: 3, name: "Survival" })).toBeInTheDocument();
		expect(card.parentElement).toHaveAttribute("data-running", "true");
		expect(await axeViolations()).toEqual([]);
	});
});

describe("StatTile as a link", () => {
	it("covers the whole tile and names the figure and where it goes", async () => {
		render(
			<StatTile
				label="Hosts offline"
				value={0}
				detail="none"
				link={{ element: createElement("a", { href: "/hosts" } as AnchorHTMLAttributes<HTMLAnchorElement>), destination: "show these hosts" }}
			/>,
		);
		const link = screen.getByRole("link", { name: "0 Hosts offline, show these hosts" });
		expect(link).toHaveAttribute("href", "/hosts");
		expect(link).toHaveTextContent("0Hosts offlinenone");
		expect(link).toHaveAccessibleDescription("none");
		expect(link).toHaveClass("border-rainbow");
		expect(await axeViolations()).toEqual([]);
	});
});

describe("ListToolbar on narrow screens", () => {
	it("collapses the filters behind a button that counts the active ones", async () => {
		narrow();
		const user = userEvent.setup();
		const onFilterChange = vi.fn();
		render(
			<ListToolbar
				text=""
				onTextChange={() => undefined}
				filters={[{ key: "status", label: "Status", value: "online", options: [{ value: "online", label: "Online" }] }]}
				onFilterChange={onFilterChange}
				end={<button type="button">Table</button>}
			/>,
		);
		const toggle = screen.getByRole("button", { name: "Filters (1)" });
		expect(toggle).toHaveAttribute("aria-expanded", "false");
		expect(screen.queryByRole("button", { name: "Online" })).toBeNull();
		expect(screen.getByRole("button", { name: "Table" })).toBeInTheDocument();
		toggle.focus();
		await user.keyboard("{Enter}");
		expect(toggle).toHaveAttribute("aria-expanded", "true");
		await user.click(screen.getByRole("button", { name: "Online" }));
		expect(onFilterChange).toHaveBeenCalledWith("status", undefined);
		expect(await axeViolations()).toEqual([]);
	});

	it("works without a search box", () => {
		render(
			<ListToolbar>
				<button type="button">Unread only</button>
			</ListToolbar>,
		);
		expect(screen.queryByRole("searchbox")).toBeNull();
		expect(screen.getByRole("button", { name: "Unread only" })).toBeInTheDocument();
	});
});

describe("Pagination", () => {
	it("is absent when there are no items", () => {
		render(<Pagination page={1} perPage={10} total={0} onPageChange={() => undefined} />);
		expect(screen.queryByRole("navigation", { name: "Pagination" })).toBeNull();
	});
});
