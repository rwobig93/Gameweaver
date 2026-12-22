import { render, screen } from "@testing-library/react";
import { BrandMark } from "./BrandMark";

describe("BrandMark", () => {
	it("is named Gameweaver by default", () => {
		render(<BrandMark />);
		const img = screen.getByRole("img", { name: "Gameweaver" });
		expect(img).toHaveAttribute("width", "32");
	});

	it("is hidden from assistive technology when decorative", () => {
		render(<BrandMark decorative size={24} />);
		expect(screen.queryByRole("img")).toBeNull();
	});
});
