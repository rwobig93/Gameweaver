import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { FloatingToolbar, OverflowMenu } from ".";

describe("FloatingToolbar", () => {
	it("is a named toolbar that reserves scroll padding while mounted", async () => {
		const { container, unmount } = render(
			<FloatingToolbar label="Page actions" end={<button type="button">Later</button>}>
				<button type="button">First</button>
			</FloatingToolbar>,
		);
		expect(screen.getByRole("toolbar", { name: "Page actions" })).toBeInTheDocument();
		expect(document.documentElement.style.scrollPaddingTop).not.toBe("");
		expect(await axeViolations(container)).toEqual([]);
		unmount();
		expect(document.documentElement.style.scrollPaddingTop).toBe("");
	});
});

describe("OverflowMenu", () => {
	it("runs the chosen item and explains disabled ones", async () => {
		const user = userEvent.setup();
		const onSelect = vi.fn();
		render(
			<OverflowMenu
				label="More"
				items={[
					{ id: "a", label: "Do it", onSelect },
					{ id: "b", label: "Not allowed", disabledReason: "Needs permission", onSelect: vi.fn() },
				]}
			/>,
		);
		await user.click(screen.getByRole("button", { name: "More" }));
		expect(await screen.findByText("Needs permission")).toBeInTheDocument();
		expect(screen.getByRole("menuitem", { name: /Not allowed/ })).toHaveAttribute("aria-disabled", "true");
		await user.click(screen.getByRole("menuitem", { name: "Do it" }));
		expect(onSelect).toHaveBeenCalledTimes(1);
	});
});
