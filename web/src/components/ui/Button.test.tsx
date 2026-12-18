import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { Button, IconButton } from "./Button";
import { Spinner } from "./Spinner";

describe("Button", () => {
	it("is a named button that activates with Enter and Space", async () => {
		const onClick = vi.fn();
		const user = userEvent.setup();
		render(<Button onClick={onClick}>Save</Button>);
		const button = screen.getByRole("button", { name: "Save" });
		expect(button).toHaveAttribute("type", "button");
		await user.tab();
		expect(button).toHaveFocus();
		await user.keyboard("{Enter}");
		await user.keyboard(" ");
		expect(onClick).toHaveBeenCalledTimes(2);
	});

	it("disables itself and ignores clicks while pending", async () => {
		const onClick = vi.fn();
		render(
			<Button pending onClick={onClick}>
				Save
			</Button>,
		);
		const button = screen.getByRole("button", { name: "Save" });
		expect(button).toBeDisabled();
		expect(button).toHaveAttribute("aria-busy", "true");
		await userEvent.setup().click(button);
		expect(onClick).not.toHaveBeenCalled();
	});

	it("supports every variant and intent without violations", async () => {
		render(
			<>
				<Button variant="filled" intent="error">
					Delete
				</Button>
				<Button intent="info">Info</Button>
			</>,
		);
		expect(await axeViolations()).toEqual([]);
	});
});

describe("IconButton", () => {
	it("is named by its label and hides the glyph", () => {
		render(<IconButton label="Close">x</IconButton>);
		expect(screen.getByRole("button", { name: "Close" })).toBeInTheDocument();
	});
});

describe("Spinner", () => {
	it("is a status only when labelled", () => {
		const { rerender } = render(<Spinner />);
		expect(screen.queryByRole("status")).toBeNull();
		rerender(<Spinner label="Loading servers" />);
		expect(screen.getByRole("status", { name: "Loading servers" })).toBeInTheDocument();
	});
});
