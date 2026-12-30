import { Fragment, useState } from "react";
import { MdAdd, MdDelete, MdEdit } from "react-icons/md";
import { Section, Stack } from "@/components/layout";
import {
	Badge,
	Button,
	CheckboxGroup,
	ConfirmDestructive,
	Dialog,
	DialogClose,
	EmptyState,
	IconButton,
	Select,
	Switch,
	Text,
	TextArea,
	TextField,
} from "@/components/ui";
import { DefinitionEdit, INTERPRETERS, type LaunchStep, type Overlay, type ResolvedLaunchStep } from "./definition";
import { PriorityReorder } from "./PriorityReorder";

const ANY_OS = "any";
const NO_INTERPRETER = "none";

interface StepFormProps {
	initial: LaunchStep;
	isNew: boolean;
	taken: ReadonlySet<string>;
	onSave: (step: LaunchStep) => void;
}

function StepForm({ initial, isNew, taken, onSave }: StepFormProps) {
	const [draft, setDraft] = useState(initial);
	const [args, setArgs] = useState(initial.args.join("\n"));
	const key = draft.key.trim();
	const keyError = key === "" ? "Enter a key" : isNew && taken.has(key) ? "A step with this key exists" : undefined;
	const executableError = draft.executable.trim() === "" ? "Enter the program or script" : undefined;
	const set = (patch: Partial<LaunchStep>) => setDraft((previous) => ({ ...previous, ...patch }));

	return (
		<form
			onSubmit={(event) => {
				event.preventDefault();
				if (!keyError && !executableError) {
					// An empty field takes the folder out again.
					const workingDir = draft.working_dir?.trim() || null;
					onSave({
						...draft,
						key,
						executable: draft.executable.trim(),
						working_dir: workingDir,
						args: args.split("\n").filter((line) => line.trim() !== ""),
					});
				}
			}}
		>
			<Stack>
				<TextField label="Key" value={draft.key} readOnly={!isNew} error={keyError} onChange={(e) => set({ key: e.target.value })} />
				<Select
					label="Operating system"
					showLabel
					value={draft.os ?? ANY_OS}
					options={[
						{ value: ANY_OS, label: "Any" },
						{ value: "windows", label: "Windows" },
						{ value: "linux", label: "Linux" },
					]}
					onValueChange={(os) => set({ os: os === "windows" || os === "linux" ? os : null })}
				/>
				<TextField
					label="Program or script"
					value={draft.executable}
					error={executableError}
					hint="Relative to the install directory"
					onChange={(e) => set({ executable: e.target.value })}
				/>
				<TextField
					label="Working folder"
					value={draft.working_dir ?? ""}
					hint="Folder inside the install directory the program starts in. Leave empty for the install directory. Needs Woven 0.3.0"
					onChange={(e) => set({ working_dir: e.target.value })}
				/>
				<Select
					label="Interpreter"
					showLabel
					value={draft.interpreter ?? NO_INTERPRETER}
					options={[{ value: NO_INTERPRETER, label: "None" }, ...INTERPRETERS.map((value) => ({ value, label: value }))]}
					onValueChange={(interpreter) => set({ interpreter: interpreter === NO_INTERPRETER ? null : interpreter })}
				/>
				<TextArea label="Arguments" hint="One argument per line" mono value={args} spellCheck={false} onChange={(e) => setArgs(e.target.value)} />
				<Stack direction="row" gap="sm">
					<Button type="submit" variant="filled" disabled={Boolean(keyError || executableError)}>
						Apply
					</Button>
					<DialogClose asChild>
						<Button intent="neutral">Cancel</Button>
					</DialogClose>
				</Stack>
			</Stack>
		</form>
	);
}

export interface StartupEditorProps {
	steps: LaunchStep[];
	onChange: (steps: LaunchStep[]) => void;
	readOnly?: boolean;
}

/** Launch steps of a default profile: processes start in list order, and several steps may share an operating system. */
export function StartupEditor({ steps, onChange, readOnly = false }: StartupEditorProps) {
	const [editing, setEditing] = useState<{ key: string | null } | null>(null);
	const ordered = DefinitionEdit.startOrder(steps);
	const current = editing?.key ? steps.find((step) => step.key === editing.key) : undefined;

	const save = (step: LaunchStep) => {
		if (current) {
			onChange(steps.map((existing) => (existing.key === current.key ? { ...existing, ...step } : existing)));
		} else {
			onChange(DefinitionEdit.arrangeSteps([...ordered, step], [...ordered.map((existing) => existing.key), step.key]));
		}
		setEditing(null);
	};

	return (
		<>
			<Section
				title="Launch steps"
				actions={
					readOnly ? undefined : (
						<Button intent="neutral" startIcon={<MdAdd aria-hidden="true" />} onClick={() => setEditing({ key: null })}>
							Add launch step
						</Button>
					)
				}
			>
				<Text tone="muted">Processes start from the top of the list down; steps for the same operating system each start as their own process.</Text>
				{ordered.length === 0 ? (
					<EmptyState level={3} title="No launch steps" description="Add a step to tell Woven which program to start." />
				) : (
					<PriorityReorder
						label="Launch steps in start order"
						disabled={readOnly}
						entries={ordered.map((step) => ({
							id: step.key,
							label: step.key,
							detail: (
								<>
									<Text as="span" mono size="sm">
										{step.executable}
									</Text>{" "}
									<Badge>{step.os ?? "any OS"}</Badge>
									{step.first_start ? (
										<Text tone="muted">
											Runs before the first start, while {step.first_start.creates} is missing
											{step.first_start.unless ? ` and there is no file like ${step.first_start.unless}` : null}
										</Text>
									) : null}
								</>
							),
							actions: readOnly ? null : (
								<>
									<IconButton label={`Edit ${step.key}`} intent="neutral" onClick={() => setEditing({ key: step.key })}>
										<MdEdit />
									</IconButton>
									<ConfirmDestructive
										targetName={step.key}
										verb="Remove"
										consequences="The step no longer starts when you save this profile."
										onConfirm={() =>
											onChange(
												DefinitionEdit.arrangeSteps(
													steps,
													ordered.filter((existing) => existing.key !== step.key).map((existing) => existing.key),
												).filter((existing) => existing.key !== step.key),
											)
										}
										trigger={
											<IconButton label={`Remove ${step.key}`} intent="error">
												<MdDelete />
											</IconButton>
										}
									/>
								</>
							),
						}))}
						onReorder={(keys) => onChange(DefinitionEdit.arrangeSteps(steps, keys))}
					/>
				)}
			</Section>
			{editing ? (
				<Dialog open title={current ? `Edit ${current.key}` : "Add launch step"} onOpenChange={(open) => !open && setEditing(null)}>
					<StepForm
						initial={current ?? { key: "", os: null, executable: "", interpreter: null, args: [], priority: ordered.length }}
						isNew={!current}
						taken={new Set(steps.map((step) => step.key))}
						onSave={save}
					/>
				</Dialog>
			) : null}
		</>
	);
}

export interface StartupOptionsProps {
	steps: ResolvedLaunchStep[];
	overlay: Overlay;
	onToggle: (stepKey: string, optionKey: string, enabled: boolean) => void;
	readOnly?: boolean;
}

/** Launch options of a shared profile: the start order belongs to the game, the profile only switches declared options. */
export function StartupOptions({ steps, overlay, onToggle, readOnly = false }: StartupOptionsProps) {
	const ordered = DefinitionEdit.startOrder(steps.map((entry) => entry.step));
	if (ordered.length === 0) {
		return <EmptyState level={3} title="No launch steps" description="The game's default profile defines no launch steps." />;
	}
	return (
		<Section title="Launch steps">
			<Text tone="muted">The start order comes from the game&apos;s default profile. This profile can switch the options each step offers.</Text>
			<PriorityReorder
				label="Launch steps in start order"
				disabled
				entries={ordered.map((step) => ({
					id: step.key,
					label: step.key,
					detail: (
						<Text as="span" mono size="sm">
							{step.executable}
						</Text>
					),
				}))}
				onReorder={() => undefined}
			/>
			{ordered.map((step) => (
				<CheckboxGroup key={step.key} label={`${step.key} options`}>
					{(step.options ?? []).length === 0 ? <Text tone="muted">No options</Text> : null}
					{(step.options ?? []).map((option) => (
						<Fragment key={option.key}>
							<Switch
								label={option.friendly_name?.trim() || option.key}
								disabled={readOnly}
								checked={DefinitionEdit.optionState(overlay, step.key, option.key) ?? option.enabled ?? false}
								onCheckedChange={(enabled) => onToggle(step.key, option.key, enabled)}
							/>
							{option.omit_when_empty ? <Text tone="muted">Left out while its value is not set</Text> : null}
						</Fragment>
					))}
				</CheckboxGroup>
			))}
		</Section>
	);
}
