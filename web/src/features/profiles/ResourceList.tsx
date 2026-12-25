import { useState } from "react";
import { MdAdd, MdDelete, MdEdit } from "react-icons/md";
import { type SimpleColumn, SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Badge, Button, ConfirmDestructive, Dialog, DialogClose, EmptyState, IconButton, Select, Switch, Text, TextField } from "@/components/ui";
import { CONTENT_TYPES, RESOURCE_KINDS, type Resource } from "./definition";

export interface ResourceListProps {
	resources: Resource[];
	onChange: (resources: Resource[]) => void;
	readOnly?: boolean;
}

const BLANK: Resource = {
	key: "",
	kind: "config_file",
	content: "ini",
	path_windows: "",
	path_linux: "",
	load_existing: true,
	restart_required: false,
	items: [],
};

interface ResourceFormProps {
	initial: Resource;
	isNew: boolean;
	taken: ReadonlySet<string>;
	onSave: (resource: Resource) => void;
}

function ResourceForm({ initial, isNew, taken, onSave }: ResourceFormProps) {
	const [draft, setDraft] = useState(initial);
	const key = draft.key.trim();
	const keyError = key === "" ? "Enter a key" : isNew && taken.has(key) ? "A resource with this key exists" : undefined;
	const set = (patch: Partial<Resource>) => setDraft((previous) => ({ ...previous, ...patch }));
	const normalised = (): Resource => ({
		...draft,
		key,
		path_windows: draft.path_windows?.trim() || null,
		path_linux: draft.path_linux?.trim() || null,
	});

	return (
		<form
			onSubmit={(event) => {
				event.preventDefault();
				if (!keyError) {
					onSave(normalised());
				}
			}}
		>
			<Stack>
				<TextField
					label="Key"
					value={draft.key}
					readOnly={!isNew}
					error={keyError}
					hint="Stable name that profiles use to patch this resource"
					onChange={(e) => set({ key: e.target.value })}
				/>
				<Select
					label="Kind"
					showLabel
					value={draft.kind}
					options={RESOURCE_KINDS.map((value) => ({ value, label: value.replaceAll("_", " ") }))}
					onValueChange={(kind) => set({ kind })}
				/>
				<Select
					label="Content type"
					showLabel
					value={draft.content}
					options={CONTENT_TYPES.map((value) => ({ value, label: value }))}
					onValueChange={(content) => set({ content })}
				/>
				<TextField
					label="Path on Linux"
					value={draft.path_linux ?? ""}
					onChange={(e) => set({ path_linux: e.target.value })}
					hint="Relative to the install directory"
				/>
				<TextField
					label="Path on Windows"
					value={draft.path_windows ?? ""}
					onChange={(e) => set({ path_windows: e.target.value })}
					hint="Relative to the install directory"
				/>
				<Switch
					label="Merge into the existing file"
					checked={draft.load_existing ?? true}
					onCheckedChange={(load_existing) => set({ load_existing })}
				/>
				<Switch
					label="Changes need a restart"
					checked={draft.restart_required ?? false}
					onCheckedChange={(restart_required) => set({ restart_required })}
				/>
				<Stack direction="row" gap="sm">
					<Button type="submit" variant="filled" disabled={Boolean(keyError)}>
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

/** Resources of a default profile: add, edit and remove the files the definition manages. */
export function ResourceList({ resources, onChange, readOnly = false }: ResourceListProps) {
	const [editing, setEditing] = useState<{ index: number | null } | null>(null);
	const current = editing && editing.index !== null ? resources[editing.index] : undefined;

	const save = (resource: Resource) => {
		if (editing?.index === null || editing === null) {
			onChange([...resources, resource]);
		} else {
			onChange(resources.map((existing, index) => (index === editing.index ? { ...resource, items: existing.items } : existing)));
		}
		setEditing(null);
	};

	const columns: SimpleColumn<Resource>[] = [
		{ id: "key", header: "Key", primary: true, cell: (resource) => resource.key },
		{ id: "kind", header: "Kind", cell: (resource) => resource.kind.replaceAll("_", " ") },
		{ id: "content", header: "Content", cell: (resource) => <Badge>{resource.content}</Badge> },
		{
			id: "path",
			header: "Path",
			cell: (resource) => (
				<Text as="span" mono size="sm">
					{resource.path_linux || resource.path_windows || ""}
				</Text>
			),
		},
		{ id: "settings", header: "Settings", align: "end", cell: (resource) => resource.items.length },
	];
	if (!readOnly) {
		columns.push({
			id: "actions",
			header: "Actions",
			hideHeader: true,
			align: "end",
			cell: (resource) => (
				<Stack direction="row" gap="sm">
					<IconButton label={`Edit ${resource.key}`} intent="neutral" onClick={() => setEditing({ index: resources.indexOf(resource) })}>
						<MdEdit />
					</IconButton>
					<ConfirmDestructive
						targetName={resource.key}
						verb="Remove"
						consequences={`Removing the resource also removes its ${resource.items.length} settings from this profile when you save.`}
						onConfirm={() => onChange(resources.filter((entry) => entry !== resource))}
						trigger={
							<IconButton label={`Remove ${resource.key}`} intent="error">
								<MdDelete />
							</IconButton>
						}
					/>
				</Stack>
			),
		});
	}

	return (
		<>
			<Section
				title="Resources"
				flush={resources.length > 0}
				actions={
					readOnly ? undefined : (
						<Button intent="neutral" startIcon={<MdAdd aria-hidden="true" />} onClick={() => setEditing({ index: null })}>
							Add resource
						</Button>
					)
				}
			>
				<SimpleTable
					caption="Resources of this profile"
					columns={columns}
					rows={resources}
					rowKey={(resource) => resource.key}
					empty={<EmptyState level={3} title="No resources" description="Resources are the files and directories the game definition manages." />}
				/>
			</Section>
			{editing ? (
				<Dialog open title={current ? `Edit ${current.key}` : "Add resource"} onOpenChange={(open) => !open && setEditing(null)}>
					<ResourceForm initial={current ?? BLANK} isNew={!current} taken={new Set(resources.map((resource) => resource.key))} onSave={save} />
				</Dialog>
			) : null}
		</>
	);
}
