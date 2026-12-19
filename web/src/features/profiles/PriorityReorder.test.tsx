import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { axeViolations } from "@/test/axe";
import { PriorityReorder } from "./PriorityReorder";

function Harness({ onReorder }: { onReorder?: (ids: string[]) => void }) {
	const [ids, setIds] = useState(["db", "web", "game"]);
	return (
		<PriorityReorder
			label="Launch steps"
			entries={ids.map((id) => ({ id, label: id }))}
			onReorder={(next) => {
				setIds(next);
				onReorder?.(next);
			}}
		/>
	);
}

function order(): string[] {
	return within(screen.getByRole("list", { name: "Launch steps" }))
		.getAllByRole("listitem")
		.map((item) => item.textContent?.replace(/^\d+/, "").trim() ?? "");
}

describe("PriorityReorder", () => {
	it("moves an entry with the Move down and Move up buttons and announces it", async () => {
		const onReorder = vi.fn();
		render(<Harness onReorder={onReorder} />);
		await userEvent.click(screen.getByRole("button", { name: "Move db down" }));
		expect(onReorder).toHaveBeenLastCalledWith(["web", "db", "game"]);
		expect(screen.getByRole("status")).toHaveTextContent("db moved to position 2 of 3");
		await userEvent.click(screen.getByRole("button", { name: "Move game up" }));
		expect(onReorder).toHaveBeenLastCalledWith(["web", "game", "db"]);
	});

	it("disables the buttons that would move past either end", () => {
		render(<Harness />);
		expect(screen.getByRole("button", { name: "Move db up" })).toBeDisabled();
		expect(screen.getByRole("button", { name: "Move game down" })).toBeDisabled();
	});

	it("moves with the arrow keys on the handle and keeps focus on it", async () => {
		render(<Harness />);
		const handle = screen.getByRole("button", { name: /^Reorder web/ });
		handle.focus();
		await userEvent.keyboard("{ArrowUp}");
		expect(order().map((text) => text.split(/Move|Reorder/)[0]?.trim())).toEqual(["web", "db", "game"]);
		expect(screen.getByRole("button", { name: /^Reorder web/ })).toHaveFocus();
	});

	it("reorders by dragging the handle onto another entry", () => {
		const onReorder = vi.fn();
		render(<Harness onReorder={onReorder} />);
		const items = screen.getAllByRole("listitem");
		const handle = screen.getByRole("button", { name: /^Reorder db/ });
		const transfer = { effectAllowed: "", setData: () => undefined };
		fireEvent.dragStart(handle, { dataTransfer: transfer });
		if (items[2]) {
			fireEvent.dragOver(items[2]);
			fireEvent.drop(items[2]);
		}
		expect(onReorder).toHaveBeenCalledWith(["web", "game", "db"]);
	});

	it("has no accessibility violations", async () => {
		render(<Harness />);
		expect(await axeViolations()).toEqual([]);
	});
});
