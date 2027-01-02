import { render, screen } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { CopyButton } from "./CopyButton";
import { Dialog } from "./Dialog";

const FAILURE = "Copy failed. Select the text and copy it yourself.";

/** A user whose browser refuses `navigator.clipboard`, as on a plain-HTTP address. */
function withoutClipboard(): UserEvent {
	const user = userEvent.setup();
	vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(new TypeError("not allowed"));
	return user;
}

/** jsdom has no `execCommand`; this one reports `result` and records what was selected at the time of the call. */
function stubExecCommand(result: boolean) {
	const seen: { text: string; inDialog: boolean }[] = [];
	const command = vi.fn(() => {
		const field = document.activeElement as HTMLTextAreaElement;
		seen.push({ text: field.value?.slice(field.selectionStart, field.selectionEnd), inDialog: field.closest('[role="dialog"]') !== null });
		return result;
	});
	Object.defineProperty(document, "execCommand", { configurable: true, value: command });
	return { command, seen };
}

describe("CopyButton without the clipboard API", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		Reflect.deleteProperty(document, "execCommand");
	});

	it("copies the selected text and removes the temporary field", async () => {
		const user = withoutClipboard();
		const { command, seen } = stubExecCommand(true);
		render(<CopyButton text={"line one\nline two"} label="Copy command" />);
		const button = screen.getByRole("button", { name: "Copy command" });
		await user.click(button);
		expect(await screen.findByText("Copied to clipboard")).toBeInTheDocument();
		expect(command).toHaveBeenCalledWith("copy");
		expect(seen).toEqual([{ text: "line one\nline two", inDialog: false }]);
		expect(document.querySelector("textarea")).toBeNull();
		expect(button).toHaveFocus();
	});

	it("keeps the selection inside an open dialog", async () => {
		const user = withoutClipboard();
		const { seen } = stubExecCommand(true);
		render(
			<Dialog open title="Add host">
				<CopyButton text="install-me" label="Copy command" />
			</Dialog>,
		);
		await user.click(await screen.findByRole("button", { name: "Copy command" }));
		expect(await screen.findByText("Copied to clipboard")).toBeInTheDocument();
		expect(seen).toEqual([{ text: "install-me", inDialog: true }]);
	});

	it("says visibly that copying failed when the browser refuses both ways", async () => {
		const user = withoutClipboard();
		stubExecCommand(false);
		render(<CopyButton text="abc" />);
		await user.click(screen.getByRole("button", { name: "Copy" }));
		const message = await screen.findByText(FAILURE);
		expect(message).not.toHaveClass("gw-sr-only");
		expect(screen.queryByText("Copied to clipboard")).toBeNull();
	});
});
