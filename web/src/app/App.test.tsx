import { render, screen } from "@testing-library/react";
import { App } from "@/app/App";

describe("App", () => {
	it("renders the title", () => {
		render(<App />);
		expect(screen.getByRole("heading", { name: "Gameweaver" })).toBeInTheDocument();
	});
});
