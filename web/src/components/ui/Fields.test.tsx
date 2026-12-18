import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { axeViolations } from "@/test/axe";
import { Combobox } from "./Combobox";
import { Field } from "./Field";
import { PasswordField } from "./PasswordField";
import { generatePassword } from "./password";
import { Select } from "./Select";
import { Switch } from "./Switch";
import { TextField } from "./TextField";

function PasswordHarness({ generate = false }: { generate?: boolean }) {
	const [value, setValue] = useState("");
	return <PasswordField label="Password" value={value} onValueChange={setValue} allowGenerate={generate} />;
}

function ComboboxHarness() {
	const [value, setValue] = useState<string | null>(null);
	return (
		<Combobox
			label="Game"
			value={value}
			onValueChange={setValue}
			options={[
				{ value: "mc", label: "Minecraft" },
				{ value: "val", label: "Valheim" },
				{ value: "terraria", label: "Terraria" },
			]}
		/>
	);
}

describe("Field and TextField", () => {
	it("ties label, hint and error to the control", async () => {
		render(<TextField label="Host name" hint="Shown in the host list" error="Required" />);
		const input = screen.getByRole("textbox", { name: "Host name" });
		expect(input).toHaveAccessibleDescription("Shown in the host list Required");
		expect(input).toBeInvalid();
		expect(await axeViolations()).toEqual([]);
	});

	it("passes control props to a custom child", () => {
		render(<Field label="Notes">{(control) => <textarea {...control} />}</Field>);
		expect(screen.getByRole("textbox", { name: "Notes" })).toBeInTheDocument();
	});
});

describe("generatePassword", () => {
	it("returns 24 characters from the allowed set and differs between calls", () => {
		const first = generatePassword();
		expect(first).toHaveLength(24);
		expect(first).toMatch(/^[A-Za-z0-9\-_.!@#$%^&*]+$/);
		expect(generatePassword()).not.toBe(first);
	});
});

describe("PasswordField", () => {
	it("toggles visibility and keeps password manager attributes", async () => {
		const user = userEvent.setup();
		render(<PasswordHarness />);
		const input = screen.getByLabelText("Password");
		expect(input).toHaveAttribute("type", "password");
		expect(input).toHaveAttribute("autocomplete", "current-password");
		await user.type(input, "secret");
		await user.click(screen.getByRole("button", { name: "Show password" }));
		expect(input).toHaveAttribute("type", "text");
		expect(screen.getByRole("button", { name: "Hide password" })).toHaveAttribute("aria-pressed", "true");
		expect(await axeViolations()).toEqual([]);
	});

	it("generates a 24 character password, reveals it and marks the field as new-password", async () => {
		const user = userEvent.setup();
		render(<PasswordHarness generate />);
		const input = screen.getByLabelText("Password");
		expect(input).toHaveAttribute("autocomplete", "new-password");
		await user.click(screen.getByRole("button", { name: "Generate password" }));
		expect((input as HTMLInputElement).value).toHaveLength(24);
		expect(input).toHaveAttribute("type", "text");
	});
});

describe("Switch", () => {
	it("is a labelled switch toggled by Space", async () => {
		const user = userEvent.setup();
		const onCheckedChange = vi.fn();
		render(<Switch label="Auto start" onCheckedChange={onCheckedChange} />);
		const toggle = screen.getByRole("switch", { name: "Auto start" });
		expect(toggle).not.toBeChecked();
		await user.tab();
		await user.keyboard(" ");
		expect(onCheckedChange).toHaveBeenCalledWith(true);
		expect(toggle).toBeChecked();
		expect(await axeViolations()).toEqual([]);
	});
});

describe("Select", () => {
	it("opens from the keyboard, selects an option and closes with Escape", async () => {
		const user = userEvent.setup();
		const onValueChange = vi.fn();
		render(
			<Select
				label="Theme"
				placeholder="Pick a theme"
				onValueChange={onValueChange}
				options={[
					{ value: "dark", label: "Dark" },
					{ value: "bright", label: "Bright" },
				]}
			/>,
		);
		const trigger = screen.getByRole("combobox", { name: "Theme" });
		await user.tab();
		expect(trigger).toHaveFocus();
		await user.keyboard("{Enter}");
		const listbox = await screen.findByRole("listbox");
		expect(within(listbox).getAllByRole("option")).toHaveLength(2);
		await user.keyboard("{Escape}");
		expect(screen.queryByRole("listbox")).toBeNull();
		expect(trigger).toHaveFocus();
		await user.keyboard("{Enter}");
		await user.click(await screen.findByRole("option", { name: "Bright" }));
		expect(onValueChange).toHaveBeenCalledWith("bright");
	});
});

describe("Combobox", () => {
	it("filters as you type and selects with the keyboard", async () => {
		const user = userEvent.setup();
		render(<ComboboxHarness />);
		const input = screen.getByRole("combobox", { name: "Game" });
		expect(input).toHaveAttribute("aria-expanded", "false");
		await user.type(input, "ter");
		expect(input).toHaveAttribute("aria-expanded", "true");
		expect(screen.getAllByRole("option")).toHaveLength(1);
		await user.keyboard("{ArrowDown}{Enter}");
		expect(input).toHaveValue("Terraria");
		expect(input).toHaveAttribute("aria-expanded", "false");
	});

	it("navigates with arrows, reports the active option and closes with Escape", async () => {
		const user = userEvent.setup();
		render(<ComboboxHarness />);
		const input = screen.getByRole("combobox", { name: "Game" });
		await user.click(input);
		await user.keyboard("{ArrowDown}{ArrowDown}");
		expect(input).toHaveAttribute("aria-activedescendant", screen.getByRole("option", { name: "Valheim" }).id);
		await user.keyboard("{Escape}");
		expect(input).toHaveAttribute("aria-expanded", "false");
		expect(await axeViolations()).toEqual([]);
	});

	it("selects with the pointer and shows an empty message", async () => {
		const user = userEvent.setup();
		render(<ComboboxHarness />);
		const input = screen.getByRole("combobox", { name: "Game" });
		await user.type(input, "zzz");
		expect(screen.getByText("No matches")).toBeInTheDocument();
		await user.clear(input);
		await user.click(screen.getByRole("option", { name: "Valheim" }));
		expect(input).toHaveValue("Valheim");
	});
});
