import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { ConfigEditor } from "./ConfigEditor";
import type { ConfigRow } from "./definition";

const ROWS: ConfigRow[] = [
	{
		id: "1",
		resourceKey: "server.properties",
		resourcePath: "server.properties",
		path: "",
		category: "",
		key: "motd",
		label: "Message of the day",
		value: "hello",
		provenance: "game_default",
		resettable: false,
	},
	{
		id: "2",
		resourceKey: "server.properties",
		resourcePath: "server.properties",
		path: "",
		category: "",
		key: "max-players",
		label: "Max players",
		value: "20",
		provenance: "shared_profile",
		resettable: true,
	},
	{
		id: "3",
		resourceKey: "game.ini",
		resourcePath: "game.ini",
		path: "",
		category: "Rules",
		key: "Difficulty",
		label: "Difficulty",
		value: "2",
		provenance: "server_override",
		resettable: false,
	},
];

describe("ConfigEditor", () => {
	it("groups settings by resource and category and shows the provenance of each", () => {
		render(<ConfigEditor rows={ROWS} onChange={() => undefined} />);
		expect(screen.getByRole("heading", { name: /server.properties/ })).toBeInTheDocument();
		expect(screen.getByRole("heading", { name: "Rules" })).toBeInTheDocument();
		expect(screen.getByText("Default")).toBeInTheDocument();
		expect(screen.getByText("Shared")).toBeInTheDocument();
		expect(screen.getByText("Override")).toBeInTheDocument();
	});

	it("filters by the search term and reports how many settings match", async () => {
		render(<ConfigEditor rows={ROWS} onChange={() => undefined} />);
		await userEvent.type(screen.getByLabelText("Search settings"), "players");
		expect(screen.getByLabelText("Max players")).toBeInTheDocument();
		expect(screen.queryByLabelText("Message of the day")).not.toBeInTheDocument();
		expect(screen.getByRole("status")).toHaveTextContent("1 of 3 settings shown");
	});

	it("reports edits and resets, and shows server errors next to the setting", async () => {
		const onChange = vi.fn();
		const onReset = vi.fn();
		render(<ConfigEditor rows={ROWS} onChange={onChange} onReset={onReset} errors={new Map([["1", "unknown placeholder"]])} />);
		await userEvent.type(screen.getByLabelText("Message of the day"), "!");
		expect(onChange).toHaveBeenLastCalledWith(ROWS[0], "hello!");
		expect(screen.getByText("unknown placeholder")).toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "Reset Max players to the inherited value" }));
		expect(onReset).toHaveBeenCalledWith(ROWS[1]);
	});

	it("has no accessibility violations", async () => {
		render(<ConfigEditor rows={ROWS} onChange={() => undefined} />);
		expect(await axeViolations()).toEqual([]);
	});
});
