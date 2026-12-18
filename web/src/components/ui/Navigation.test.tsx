import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { Button } from "./Button";
import { Tabs } from "./Tabs";
import { Tooltip } from "./Tooltip";

describe("Tabs", () => {
	it("exposes tabs, moves with arrow keys and shows the active panel", async () => {
		const user = userEvent.setup();
		render(
			<Tabs
				label="Server sections"
				tabs={[
					{ value: "console", label: "Console", content: "Console panel" },
					{ value: "files", label: "Files", content: "Files panel" },
				]}
			/>,
		);
		expect(screen.getByRole("tablist", { name: "Server sections" })).toBeInTheDocument();
		const console_ = screen.getByRole("tab", { name: "Console" });
		expect(console_).toHaveAttribute("aria-selected", "true");
		expect(screen.getByRole("tabpanel", { name: "Console" })).toHaveTextContent("Console panel");
		await user.tab();
		expect(console_).toHaveFocus();
		await user.keyboard("{ArrowRight}");
		expect(screen.getByRole("tab", { name: "Files" })).toHaveFocus();
		expect(screen.getByRole("tab", { name: "Files" })).toHaveAttribute("aria-selected", "true");
		expect(await axeViolations()).toEqual([]);
	});
});

describe("Tooltip", () => {
	it("shows on keyboard focus, describes the trigger and hides with Escape", async () => {
		const user = userEvent.setup();
		render(
			<Tooltip content="Restart the server">
				<Button>Restart</Button>
			</Tooltip>,
		);
		await user.tab();
		const tooltip = await screen.findByRole("tooltip");
		expect(tooltip).toHaveTextContent("Restart the server");
		expect(screen.getByRole("button", { name: "Restart" })).toHaveAccessibleDescription("Restart the server");
		await user.keyboard("{Escape}");
		expect(screen.queryByRole("tooltip")).toBeNull();
	});
});
