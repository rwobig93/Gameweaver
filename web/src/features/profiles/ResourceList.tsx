import { useState } from "react";
import { MdAdd, MdDelete, MdEdit } from "react-icons/md";
import { Badge, Button, ConfirmDestructive, Dialog, DialogClose, EmptyState, IconButton, Select, Switch, TextField } from "@/components/ui";
import { CONTENT_TYPES, RESOURCE_KINDS, type Resource } from "./definition";
import classes from "./shared.module.css";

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
			className={classes.form}
			onSubmit={(event) => {
				event.preventDefault();
				if (!keyError) {
					onSave(normalised());
				}
			}}
		>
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
				value={draft.kind}
				options={RESOURCE_KINDS.map((value) => ({ value, label: value.replaceAll("_", " ") }))}
				onValueChange={(kind) => set({ kind })}
			/>
			<Select
				label="Content type"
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
			<Switch label="Merge into the existing file" checked={draft.load_existing ?? true} onCheckedChange={(load_existing) => set({ load_existing })} />
			<Switch
				label="Changes need a restart"
				checked={draft.restart_required ?? false}
				onCheckedChange={(restart_required) => set({ restart_required })}
			/>
			<div className={classes.row}>
				<Button type="submit" variant="filled" disabled={Boolean(keyError)}>
					Apply
				</Button>
				<DialogClose asChild>
					<Button intent="secondary">Cancel</Button>
				</DialogClose>
			</div>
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

	return (
		<div className={classes.stack}>
			{!readOnly ? (
				<div>
					<Button startIcon={<MdAdd aria-hidden="true" />} onClick={() => setEditing({ index: null })}>
						Add resource
					</Button>
				</div>
			) : null}
			{resources.length === 0 ? (
				<EmptyState title="No resources" description="Resources are the files and directories the game definition manages." />
			) : (
				<div className={classes.tableWrap}>
					<table className={classes.table}>
						<caption className={classes.muted}>Resources of this profile</caption>
						<thead>
							<tr>
								<th scope="col">Key</th>
								<th scope="col">Kind</th>
								<th scope="col">Content</th>
								<th scope="col">Path</th>
								<th scope="col">Settings</th>
								{readOnly ? null : (
									<th scope="col">
										<span className="gw-sr-only">Actions</span>
									</th>
								)}
							</tr>
						</thead>
						<tbody>
							{resources.map((resource, index) => (
								<tr key={resource.key}>
									<th scope="row">{resource.key}</th>
									<td>{resource.kind.replaceAll("_", " ")}</td>
									<td>
										<Badge>{resource.content}</Badge>
									</td>
									<td className={classes.mono}>{resource.path_linux || resource.path_windows || ""}</td>
									<td>{resource.items.length}</td>
									{readOnly ? null : (
										<td>
											<span className={classes.row}>
												<IconButton label={`Edit ${resource.key}`} intent="secondary" onClick={() => setEditing({ index })}>
													<MdEdit />
												</IconButton>
												<ConfirmDestructive
													targetName={resource.key}
													verb="Remove"
													consequences={`Removing the resource also removes its ${resource.items.length} settings from this profile when you save.`}
													onConfirm={() => onChange(resources.filter((_, position) => position !== index))}
													trigger={
														<IconButton label={`Remove ${resource.key}`} intent="error">
															<MdDelete />
														</IconButton>
													}
												/>
											</span>
										</td>
									)}
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
			{editing ? (
				<Dialog open title={current ? `Edit ${current.key}` : "Add resource"} onOpenChange={(open) => !open && setEditing(null)}>
					<ResourceForm initial={current ?? BLANK} isNew={!current} taken={new Set(resources.map((resource) => resource.key))} onSave={save} />
				</Dialog>
			) : null}
		</div>
	);
}
