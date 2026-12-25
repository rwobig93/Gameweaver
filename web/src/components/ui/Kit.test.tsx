import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { axeViolations } from "@/test/axe";
import { Alert } from "./Alert";
import { Button } from "./Button";
import { CheckboxGroup } from "./CheckboxGroup";
import { CodeBlock } from "./CodeBlock";
import { FileInput } from "./FileInput";
import { FormRow } from "./FormRow";
import { RadioGroup } from "./RadioGroup";
import { SegmentedControl } from "./SegmentedControl";
import { Select } from "./Select";
import { Text } from "./Text";
import { TextArea } from "./TextArea";

describe("Button as a child", () => {
	it("gives a link the button look and keeps it a link", async () => {
		const onClick = vi.fn((event: { preventDefault: () => void }) => event.preventDefault());
		render(
			<Button asChild intent="neutral" variant="text" onClick={onClick}>
				<a href="/hosts">Add a host</a>
			</Button>,
		);
		const link = screen.getByRole("link", { name: "Add a host" });
		expect(link).not.toHaveAttribute("type");
		await userEvent.setup().click(link);
		expect(onClick).toHaveBeenCalledOnce();
		expect(await axeViolations()).toEqual([]);
	});

	it("ignores clicks while disabled", async () => {
		const onClick = vi.fn();
		render(
			<Button asChild disabled onClick={onClick}>
				<a href="/hosts">Add a host</a>
			</Button>,
		);
		const link = screen.getByRole("link", { name: "Add a host" });
		expect(link).toHaveAttribute("aria-disabled", "true");
		await userEvent.setup().click(link);
		expect(onClick).not.toHaveBeenCalled();
	});
});

describe("Alert", () => {
	it("announces errors as alerts, other tones as status, and can be dismissed", async () => {
		const onDismiss = vi.fn();
		const user = userEvent.setup();
		render(
			<>
				<Alert tone="error" title="Save failed">
					Try again
				</Alert>
				<Alert tone="warning" onDismiss={onDismiss} action={<button type="button">Set up</button>}>
					Email is not set up
				</Alert>
				<Alert role="note">Fixed note</Alert>
			</>,
		);
		expect(screen.getByRole("alert")).toHaveTextContent("Save failed");
		expect(screen.getByRole("status")).toHaveTextContent("Email is not set up");
		expect(screen.getByRole("note")).toHaveTextContent("Fixed note");
		await user.tab();
		expect(screen.getByRole("button", { name: "Set up" })).toHaveFocus();
		await user.tab();
		await user.keyboard("{Enter}");
		expect(onDismiss).toHaveBeenCalledOnce();
		expect(await axeViolations()).toEqual([]);
	});
});

function Views() {
	const [value, setValue] = useState<"5m" | "1h">("5m");
	return (
		<SegmentedControl
			label="Time range"
			value={value}
			onChange={setValue}
			options={[
				{ value: "5m", label: "5m", srLabel: "Last 5 minutes" },
				{ value: "1h", label: "1h", srLabel: "Last hour" },
			]}
		/>
	);
}

describe("SegmentedControl", () => {
	it("presses exactly the chosen option and changes from the keyboard", async () => {
		const user = userEvent.setup();
		render(<Views />);
		expect(screen.getByRole("group", { name: "Time range" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Last 5 minutes" })).toHaveAttribute("aria-pressed", "true");
		await user.tab();
		await user.tab();
		await user.keyboard(" ");
		expect(screen.getByRole("button", { name: "Last hour" })).toHaveAttribute("aria-pressed", "true");
		expect(screen.getByRole("button", { name: "Last 5 minutes" })).toHaveAttribute("aria-pressed", "false");
		expect(await axeViolations()).toEqual([]);
	});
});

function Verbs({ onValue }: { onValue: (value: string[]) => void }) {
	const [value, setValue] = useState<string[]>(["start"]);
	return (
		<CheckboxGroup
			label="Permissions"
			hint="What the role may do"
			error="Pick at least one"
			value={value}
			onChange={(next) => {
				setValue(next);
				onValue(next);
			}}
			options={[
				{ value: "start", label: "Start", hint: "Start a server" },
				{ value: "stop", label: "Stop" },
				{ value: "delete", label: "Delete", disabled: true },
			]}
		/>
	);
}

describe("Checkbox and CheckboxGroup", () => {
	it("names the group and each box, keeps hints as descriptions and toggles with Space", async () => {
		const onValue = vi.fn();
		const user = userEvent.setup();
		render(<Verbs onValue={onValue} />);
		expect(screen.getByRole("group", { name: "Permissions" })).toHaveAccessibleDescription("What the role may do Pick at least one");
		expect(screen.getByRole("checkbox", { name: "Start" })).toHaveAccessibleDescription("Start a server");
		expect(screen.getByRole("checkbox", { name: "Delete" })).toBeDisabled();
		await user.tab();
		await user.tab();
		await user.keyboard(" ");
		expect(onValue).toHaveBeenLastCalledWith(["start", "stop"]);
		expect(await axeViolations()).toEqual([]);
	});
});

function Hosts() {
	const [value, setValue] = useState("alpha");
	return (
		<RadioGroup
			label="Host"
			variant="cards"
			value={value}
			onChange={setValue}
			options={[
				{ value: "alpha", label: "Alpha", meta: <span>online</span> },
				{ value: "bravo", label: "Bravo", hint: "Costs 10 credits" },
				{ value: "charlie", label: "Charlie", disabled: true },
			]}
		/>
	);
}

describe("RadioGroup", () => {
	it("moves the choice with the arrow keys and describes each option", async () => {
		const user = userEvent.setup();
		render(<Hosts />);
		expect(screen.getByRole("radiogroup", { name: "Host" })).toBeInTheDocument();
		expect(screen.getByRole("radio", { name: "Bravo" })).toHaveAccessibleDescription("Costs 10 credits");
		await user.tab();
		expect(screen.getByRole("radio", { name: "Alpha" })).toHaveFocus();
		await user.keyboard("{ArrowDown}");
		expect(screen.getByRole("radio", { name: "Bravo" })).toBeChecked();
		expect(await axeViolations()).toEqual([]);
	});
});

describe("Form controls", () => {
	it("labels text areas, file inputs and visible selects", async () => {
		const user = userEvent.setup();
		render(
			<FormRow actions={<button type="button">Add</button>}>
				<TextArea label="Arguments" mono hint="One per line" />
				<FileInput label="Theme file" accept=".json" />
				<Select label="Protocol" showLabel error="Choose one" options={[{ value: "udp", label: "UDP" }]} />
			</FormRow>,
		);
		await user.type(screen.getByRole("textbox", { name: "Arguments" }), "-port");
		expect(screen.getByRole("textbox", { name: "Arguments" })).toHaveValue("-port");
		expect(screen.getByLabelText("Theme file")).toHaveAttribute("type", "file");
		expect(screen.getByRole("combobox", { name: "Protocol" })).toHaveAccessibleDescription("Choose one");
		expect(screen.getByText("Protocol", { selector: "label" })).toBeInTheDocument();
		await user.tab();
		expect(screen.getByLabelText("Theme file")).toHaveFocus();
		expect(await axeViolations()).toEqual([]);
	});

	it("copies a code block by its name", async () => {
		const user = userEvent.setup();
		render(
			<>
				<Text tone="muted" size="sm" mono>
					req-1
				</Text>
				<CodeBlock label="install command" code="run --now" />
			</>,
		);
		await user.click(screen.getByRole("button", { name: "Copy install command" }));
		expect(await navigator.clipboard.readText()).toBe("run --now");
		expect(await axeViolations()).toEqual([]);
	});
});
