import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { DefinitionEdit, type ResolvedVariable } from "./definition";
import { VariablesEditor } from "./VariablesEditor";

const session: ResolvedVariable = { spec: { label: "Session", default: "Home", help: "Shown in the list" }, value: "Home", provenance: "game_default" };

describe("VariablesEditor", () => {
	it("shows nothing for a game without variables", () => {
		const { container } = render(<VariablesEditor variables={undefined} overlay={null} onChange={vi.fn()} />);
		expect(container).toBeEmptyDOMElement();
	});

	it("changes and resets a value of this profile only", async () => {
		const onChange = vi.fn();
		const overlay = DefinitionEdit.setVariable(DefinitionEdit.emptyOverlay(), "session", "Away");
		render(<VariablesEditor variables={{ session }} overlay={overlay} onChange={onChange} />);
		const field = screen.getByLabelText("Session");
		expect(field).toHaveValue("Away");
		await userEvent.type(field, "s");
		expect(onChange).toHaveBeenLastCalledWith("session", "Aways");
		await userEvent.click(screen.getByRole("button", { name: "Reset Session to the inherited value" }));
		expect(onChange).toHaveBeenLastCalledWith("session", null);
		expect(DefinitionEdit.setVariable(overlay, "session", null)).toEqual(DefinitionEdit.emptyOverlay());
	});

	it("says which text the server refuses", () => {
		const overlay = DefinitionEdit.setVariable(DefinitionEdit.emptyOverlay(), "session", "-x");
		render(<VariablesEditor variables={{ session }} overlay={overlay} onChange={vi.fn()} />);
		expect(screen.getByText(/with a letter or digit at both ends/)).toBeInTheDocument();
	});
});
