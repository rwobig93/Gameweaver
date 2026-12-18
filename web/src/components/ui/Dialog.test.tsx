import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { AlertDialog } from "./AlertDialog";
import { Button } from "./Button";
import { ConfirmDestructive } from "./ConfirmDestructive";
import { Dialog, DialogClose } from "./Dialog";

describe("Dialog", () => {
	function renderDialog() {
		return render(
			<Dialog
				trigger={<Button>Open</Button>}
				title="Edit host"
				description="Change the host name"
				footer={
					<DialogClose asChild>
						<Button>Done</Button>
					</DialogClose>
				}
			>
				<p>Body</p>
			</Dialog>,
		);
	}

	it("opens as a named modal dialog and passes axe", async () => {
		const user = userEvent.setup();
		renderDialog();
		await user.click(screen.getByRole("button", { name: "Open" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit host" });
		expect(dialog).toHaveAccessibleDescription("Change the host name");
		expect(await axeViolations()).toEqual([]);
	});

	it("closes with Escape and returns focus to the trigger", async () => {
		const user = userEvent.setup();
		renderDialog();
		const trigger = screen.getByRole("button", { name: "Open" });
		await user.click(trigger);
		await screen.findByRole("dialog");
		await user.keyboard("{Escape}");
		expect(screen.queryByRole("dialog")).toBeNull();
		expect(trigger).toHaveFocus();
	});

	it("closes from the close button", async () => {
		const user = userEvent.setup();
		renderDialog();
		await user.click(screen.getByRole("button", { name: "Open" }));
		await user.click(await screen.findByRole("button", { name: "Close" }));
		expect(screen.queryByRole("dialog")).toBeNull();
	});
});

describe("AlertDialog", () => {
	it("is an alertdialog whose initial focus is Cancel and which closes with Escape", async () => {
		const user = userEvent.setup();
		render(
			<AlertDialog
				trigger={<Button>Open</Button>}
				title="Stop server"
				description="Players are disconnected"
				actionLabel="Stop"
				onAction={() => undefined}
			/>,
		);
		const trigger = screen.getByRole("button", { name: "Open" });
		await user.click(trigger);
		expect(await screen.findByRole("alertdialog", { name: "Stop server" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
		expect(await axeViolations()).toEqual([]);
		await user.keyboard("{Escape}");
		expect(screen.queryByRole("alertdialog")).toBeNull();
		expect(trigger).toHaveFocus();
	});

	it("runs the action", async () => {
		const user = userEvent.setup();
		const onAction = vi.fn();
		render(<AlertDialog open title="Stop server" description="Players are disconnected" actionLabel="Stop" onAction={onAction} />);
		await user.click(screen.getByRole("button", { name: "Stop" }));
		expect(onAction).toHaveBeenCalledOnce();
	});
});

describe("ConfirmDestructive", () => {
	function renderConfirm(onConfirm = vi.fn(), requireTyping = true) {
		render(
			<ConfirmDestructive
				trigger={<Button>Remove</Button>}
				targetName="Survival"
				consequences="The server and its world are deleted."
				verb="Delete"
				requireTyping={requireTyping}
				onConfirm={onConfirm}
			/>,
		);
		return onConfirm;
	}

	it("names the target, focuses Cancel and labels the danger button with the verb", async () => {
		const user = userEvent.setup();
		renderConfirm();
		await user.click(screen.getByRole("button", { name: "Remove" }));
		const dialog = await screen.findByRole("alertdialog", { name: "Delete Survival?" });
		expect(dialog).toHaveAccessibleDescription("The server and its world are deleted.");
		expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
		expect(screen.getByRole("button", { name: "Delete" })).toBeDisabled();
		expect(await axeViolations()).toEqual([]);
	});

	it("enables the danger button only once the name is typed, then confirms and closes", async () => {
		const user = userEvent.setup();
		const onConfirm = renderConfirm();
		await user.click(screen.getByRole("button", { name: "Remove" }));
		const input = await screen.findByRole("textbox", { name: "Type Survival to confirm" });
		await user.type(input, "Surviva");
		expect(screen.getByRole("button", { name: "Delete" })).toBeDisabled();
		await user.type(input, "l");
		await user.click(screen.getByRole("button", { name: "Delete" }));
		expect(onConfirm).toHaveBeenCalledOnce();
		expect(screen.queryByRole("alertdialog")).toBeNull();
	});

	it("skips typing when not required and stays open when the handler rejects", async () => {
		const user = userEvent.setup();
		const onConfirm = vi.fn().mockRejectedValue(new Error("failed"));
		renderConfirm(onConfirm, false);
		await user.click(screen.getByRole("button", { name: "Remove" }));
		expect(screen.queryByRole("textbox")).toBeNull();
		await user.click(await screen.findByRole("button", { name: "Delete" }));
		expect(onConfirm).toHaveBeenCalledOnce();
		expect(screen.getByRole("alertdialog")).toBeInTheDocument();
	});
});
