import { render, screen } from "@testing-library/react";
import { axeViolations } from "@/test/axe";
import { Badge } from "./Badge";
import { Card } from "./Card";
import { SectionHeader } from "./SectionHeader";

describe("Badge", () => {
	it("renders its text", () => {
		render(<Badge tone="success">Beta</Badge>);
		expect(screen.getByText("Beta")).toBeInTheDocument();
	});
});

describe("Card", () => {
	it("passes through attributes and children", () => {
		render(
			<Card aria-label="Host summary" role="group">
				Content
			</Card>,
		);
		expect(screen.getByRole("group", { name: "Host summary" })).toHaveTextContent("Content");
	});
});

describe("SectionHeader", () => {
	it("is a heading of the requested level with actions", async () => {
		render(<SectionHeader title="Hosts" level={3} actions={<button type="button">Add</button>} />);
		expect(screen.getByRole("heading", { level: 3, name: "Hosts" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Add" })).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
	});
});
