import { render, screen } from "@testing-library/react";
import { axeViolations } from "@/test/axe";
import { StatusBadge } from "./StatusBadge";
import { ALL_STATUSES, STATUS_DEFINITIONS } from "./status";

describe("StatusBadge", () => {
	it.each(ALL_STATUSES)("renders a text label and a hidden icon for %s", (state) => {
		const { container } = render(<StatusBadge state={state} />);
		expect(screen.getByText(STATUS_DEFINITIONS[state].label)).toBeInTheDocument();
		expect(STATUS_DEFINITIONS[state].label.length).toBeGreaterThan(0);
		expect(container.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
	});

	it("falls back to Unknown for a state outside the vocabulary", () => {
		render(<StatusBadge state="hibernating" />);
		expect(screen.getByText("Unknown")).toBeInTheDocument();
	});

	it("uses the existing attention effect for failing states", () => {
		const { container } = render(<StatusBadge state="crashed" />);
		expect(container.firstElementChild).toHaveClass("border-pulse-error");
	});

	it("has no accessibility violations across the vocabulary", async () => {
		render(
			<ul>
				{ALL_STATUSES.map((state) => (
					<li key={state}>
						<StatusBadge state={state} />
					</li>
				))}
			</ul>,
		);
		expect(await axeViolations()).toEqual([]);
	});
});
