import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { CollapsibleSection, FilterItem, filterTerms, matchesFilter, PageFilterBar, PageFilterScope, usePageFilter, useSectionState } from ".";

describe("matchesFilter", () => {
	it("wants every word somewhere, whatever the case", () => {
		const field = ["Largest upload", "files.max_upload_bytes", [10, "on"], null, false];
		expect(matchesFilter(field, filterTerms("  UPLOAD 10 "))).toBe(true);
		expect(matchesFilter(field, filterTerms("upload banner"))).toBe(false);
		expect(matchesFilter(field, filterTerms("false null"))).toBe(false);
		expect(matchesFilter(field, [])).toBe(true);
	});
});

function Note() {
	const [note, setNote] = useState("");
	return <input aria-label="Note" value={note} onChange={(event) => setNote(event.target.value)} />;
}

function Page() {
	const filter = usePageFilter();
	const sections = useSectionState("test");
	return (
		<PageFilterScope filter={filter} sections={sections}>
			<PageFilterBar filter={filter} sections={sections} />
			<CollapsibleSection id="one" title="Alpha" footer={<button type="button">Apply</button>}>
				<FilterItem terms={["first field"]}>
					<Note />
				</FilterItem>
				<FilterItem terms={["second field"]}>
					<p>Second</p>
				</FilterItem>
			</CollapsibleSection>
			<CollapsibleSection id="two" title="Beta" searchContent>
				<p>Version 1.2.3</p>
			</CollapsibleSection>
		</PageFilterScope>
	);
}

describe("page filter", () => {
	beforeEach(() => window.sessionStorage.clear());

	it("opens from the keyboard and hides closed content from it", async () => {
		await renderWithApp(<Page />);
		const alpha = screen.getByRole("button", { name: "Alpha" });
		expect(screen.getByRole("heading", { level: 2, name: "Alpha" })).toContainElement(alpha);
		expect(screen.queryByRole("textbox", { name: "Note" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Apply" })).toBeNull();
		alpha.focus();
		await userEvent.keyboard("{Enter}");
		expect(alpha).toHaveAttribute("aria-expanded", "true");
		expect(screen.getByRole("button", { name: "Apply" })).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
	});

	it("shows matches only, keeps what was typed into a field and restores the state", async () => {
		await renderWithApp(<Page />);
		await userEvent.click(screen.getByRole("button", { name: "Alpha" }));
		await userEvent.type(screen.getByRole("textbox", { name: "Note" }), "kept");
		const box = screen.getByRole("searchbox", { name: "Filter this page" });

		await userEvent.type(box, "second");
		expect(screen.queryByRole("textbox", { name: "Note" })).toBeNull();
		expect(screen.queryByRole("region", { name: "Beta" })).toBeNull();
		expect(screen.getByRole("status")).toHaveTextContent("1 match");

		await userEvent.clear(box);
		await userEvent.type(box, "alpha");
		expect(screen.getByRole("status")).toHaveTextContent("2 matches");

		await userEvent.clear(box);
		await userEvent.type(box, "1.2.3");
		expect(screen.getByText("Version 1.2.3")).toBeVisible();
		expect(screen.queryByRole("region", { name: "Alpha" })).toBeNull();

		await userEvent.clear(box);
		expect(screen.getByRole("textbox", { name: "Note" })).toHaveValue("kept");
		expect(screen.getByRole("button", { name: "Beta" })).toHaveAttribute("aria-expanded", "false");
		expect(screen.getByRole("status")).toBeEmptyDOMElement();
		expect(window.sessionStorage.getItem("gw.sections.test")).toBe('["one"]');
	});

	it("opens the section a link points to", async () => {
		await renderWithApp(<Page />, "/#two");
		expect(await screen.findByRole("button", { name: "Beta" })).toHaveAttribute("aria-expanded", "true");
		expect(screen.getByRole("button", { name: "Alpha" })).toHaveAttribute("aria-expanded", "false");
	});
});

const switched = vi.fn();

function Editable({ refused }: { refused: boolean }) {
	const filter = usePageFilter();
	const sections = useSectionState("test");
	const [host, setHost] = useState("mail.example.test");
	const [on, setOn] = useState(true);
	return (
		<PageFilterScope filter={filter} sections={sections}>
			<PageFilterBar filter={filter} sections={sections} />
			<CollapsibleSection id="one" title="Alpha">
				<FilterItem terms={["Server", host]}>
					<input aria-label="Server" value={host} onChange={(event) => setHost(event.target.value)} />
				</FilterItem>
				<FilterItem terms={["Codes", on ? "enabled" : "disabled"]}>
					<input
						type="checkbox"
						aria-label="Codes"
						checked={on}
						onChange={() => {
							switched(!on);
							setOn(!on);
						}}
					/>
				</FilterItem>
				<FilterItem terms={["Port"]} error={refused}>
					<input aria-label="Port" aria-invalid={refused} />
				</FilterItem>
			</CollapsibleSection>
		</PageFilterScope>
	);
}

describe("page filter while values change", () => {
	beforeEach(() => window.sessionStorage.clear());

	const box = () => screen.getByRole("searchbox", { name: "Filter this page" });

	it("keeps a field found by its value while it is edited, until the typed text changes", async () => {
		await renderWithApp(<Editable refused={false} />);
		await userEvent.type(box(), "mail");
		const field = screen.getByRole("textbox", { name: "Server" });
		await userEvent.clear(field);
		await userEvent.type(field, "smtp");
		expect(field).toBeVisible();
		expect(field).toHaveFocus();
		expect(screen.getByRole("region", { name: "Alpha" })).toBeVisible();
		expect(screen.getByRole("status")).toHaveTextContent("1 match");

		await userEvent.type(box(), ".");
		expect(screen.queryByRole("textbox", { name: "Server" })).toBeNull();
		expect(screen.queryByRole("region", { name: "Alpha" })).toBeNull();
		expect(screen.getByRole("status")).toHaveTextContent("No matches");

		// Going back to an earlier text does not bring the old result back
		await userEvent.type(box(), "{Backspace}");
		expect(screen.queryByRole("textbox", { name: "Server" })).toBeNull();
	});

	it("keeps a switch that saves at once where it was clicked", async () => {
		await renderWithApp(<Editable refused={false} />);
		await userEvent.type(box(), "enabled");
		await userEvent.click(screen.getByRole("checkbox", { name: "Codes" }));
		expect(switched).toHaveBeenCalledWith(false);
		expect(screen.getByRole("checkbox", { name: "Codes" })).toBeVisible();
		expect(screen.getByRole("status")).toHaveTextContent("1 match");
		await userEvent.clear(box());
		await userEvent.type(box(), "enabled");
		expect(screen.queryByRole("checkbox", { name: "Codes" })).toBeNull();
		expect(screen.getByRole("status")).toHaveTextContent("No matches");
	});

	it("does not take the focus again when the section of a refused field is opened again", async () => {
		await renderWithApp(<Editable refused />);
		await waitFor(() => expect(screen.getByRole("textbox", { name: "Port" })).toHaveFocus());
		const alpha = screen.getByRole("button", { name: "Alpha" });
		await userEvent.click(alpha);
		await userEvent.click(alpha);
		expect(alpha).toHaveAttribute("aria-expanded", "true");
		expect(alpha).toHaveFocus();
	});
});
