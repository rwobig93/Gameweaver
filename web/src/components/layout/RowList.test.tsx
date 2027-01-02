import { render, screen } from "@testing-library/react";
import { axeViolations } from "@/test/axe";
import { RowList, RowListItem } from "./RowList";

describe("RowList", () => {
	it("keeps the rows of one named list, with actions only where given", async () => {
		const { container } = render(
			<RowList aria-label="Issues">
				<RowListItem status={<span>Offline</span>} actions={<button type="button">View</button>}>
					Alpha
				</RowListItem>
				<RowListItem status={<span>Error</span>}>Beta</RowListItem>
			</RowList>,
		);
		expect(screen.getByRole("list", { name: "Issues" }).tagName).toBe("UL");
		expect(screen.getAllByRole("listitem")).toHaveLength(2);
		expect(screen.getAllByRole("button")).toHaveLength(1);
		expect(await axeViolations(container)).toEqual([]);
	});

	it("is an ordered list for steps and passes the row attributes on", () => {
		render(
			<RowList ordered aria-label="Steps">
				<RowListItem status="Done" aria-current="step">
					Download
				</RowListItem>
			</RowList>,
		);
		expect(screen.getByRole("list", { name: "Steps" }).tagName).toBe("OL");
		expect(screen.getByRole("listitem")).toHaveAttribute("aria-current", "step");
	});
});
