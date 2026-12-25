import { render, screen } from "@testing-library/react";
import { Badge } from "./Badge";
import { Card } from "./Card";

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
