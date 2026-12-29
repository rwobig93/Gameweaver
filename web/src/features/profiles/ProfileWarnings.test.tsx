import { render, screen } from "@testing-library/react";
import { DefinitionEdit, type Overlay } from "./definition";
import { ProfileWarnings } from "./ProfileWarnings";

describe("ProfileWarnings", () => {
	it("names the layer of a change without a target and lists overlapping items", () => {
		render(
			<ProfileWarnings
				resolve={[
					{ layer: "shared_profile", code: "unknown_step", target: "old" },
					{ layer: "server_override", code: "something_new", target: "x" },
				]}
				overlaps={[{ location: "resources.cfg", code: "overlap", message: "/a holds /a/b" }]}
			/>,
		);
		const lines = screen.getAllByRole("listitem").map((item) => item.textContent);
		expect(lines).toHaveLength(3);
		expect(lines[0]).toContain("The shared profile changes the start-up step old");
		expect(lines[1]).toContain("does not apply: x");
		expect(lines[2]).toBe("/a holds /a/b");
	});

	it("shows nothing without warnings", () => {
		const { container } = render(<ProfileWarnings />);
		expect(container).toBeEmptyDOMElement();
	});
});

describe("overlay edits", () => {
	it("keep patches the editor has no field for", () => {
		const overlay = {
			schema_version: 2,
			resources: [{ key: "cfg", path_linux: "other.ini", items: [{ key: "a", value: "1" }] }],
			launch: [{ step: "server", args: ["-x"], env: { A: null } }],
			stop: { graceful_timeout_secs: 9 },
		} as unknown as Overlay;
		const row = DefinitionEdit.rowsOfDefinition({
			schema_version: 1,
			resources: [{ key: "cfg", kind: "config_file", content: "ini", items: [{ key: "a", value: "0" }] }],
			launch: [],
		})[0];
		if (!row) {
			throw new Error("a row");
		}
		const reset = DefinitionEdit.setOverlayOption(DefinitionEdit.resetOverlayValue(overlay, row), "server", "log", true);
		expect(reset).toMatchObject({
			schema_version: 2,
			resources: [{ key: "cfg", path_linux: "other.ini", items: [] }],
			launch: [{ step: "server", args: ["-x"], env: { A: null }, options: { log: true } }],
			stop: { graceful_timeout_secs: 9 },
		});
	});
});
