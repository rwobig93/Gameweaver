import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { KitGallery } from "./KitGallery";

describe("KitGallery", () => {
	it("renders every shared component without axe violations", async () => {
		await renderWithApp(<KitGallery />, "/__style");
		expect(await screen.findByRole("heading", { level: 1, name: "Survival" })).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
		await userEvent.setup().click(screen.getByRole("button", { name: "Tabs and select" }));
		expect(screen.getByRole("tablist", { name: "Sample tabs" })).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
		// axe walks every shared component twice, the longest test of the suite
	}, 60_000);
});
