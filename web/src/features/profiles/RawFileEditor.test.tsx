import { render, screen } from "@testing-library/react";
import { RawFileEditor } from "./RawFileEditor";

describe("RawFileEditor", () => {
	it("refuses a file the server marks as binary and offers no editing area", () => {
		render(<RawFileEditor label="Config" language="ini" value="" onChange={() => undefined} binary />);
		expect(screen.getByRole("note")).toHaveTextContent("binary");
		expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
	});

	it("loads the editor lazily and exposes it as a labelled multi-line textbox", async () => {
		render(<RawFileEditor label="Profile document" language="json" value='{"a":1}' onChange={() => undefined} />);
		const editor = await screen.findByRole("textbox", { name: "Profile document" }, { timeout: 10_000 });
		expect(editor).toHaveAttribute("aria-multiline", "true");
		expect(editor).toHaveTextContent('"a"');
	});
});
