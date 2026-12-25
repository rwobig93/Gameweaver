import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import { MdArrowUpward, MdCreateNewFolder, MdDelete, MdDescription, MdDownload, MdDriveFileRenameOutline, MdFolder, MdUploadFile } from "react-icons/md";
import { Section, Stack } from "@/components/layout";
import {
	Alert,
	AlertDialog,
	Button,
	Card,
	ConfirmDestructive,
	Dialog,
	DialogClose,
	EmptyState,
	ErrorState,
	IconButton,
	ProgressBar,
	Skeleton,
	Switch,
	Text,
	TextField,
	useToast,
} from "@/components/ui";
import { formatBytes } from "@/features/metrics/format";
import { RawFileEditor } from "@/features/profiles/RawFileEditor";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { type FileEntry, filesApi } from "../api";
import { useFailureToast } from "../notify";
import classes from "../Servers.module.css";

export function joinPath(directory: string, name: string): string {
	return directory === "" ? name : `${directory}/${name}`;
}

export function parentOf(path: string): string {
	const cut = path.lastIndexOf("/");
	return cut < 0 ? "" : path.slice(0, cut);
}

export function languageOf(path: string): "json" | "ini" | "xml" | "text" {
	const extension = path.slice(path.lastIndexOf(".") + 1).toLowerCase();
	if (extension === "json") {
		return "json";
	}
	if (["ini", "cfg", "conf", "properties", "toml"].includes(extension)) {
		return "ini";
	}
	return extension === "xml" ? "xml" : "text";
}

function Crumbs({ path, onOpen }: { path: string; onOpen: (path: string) => void }) {
	const parts = path === "" ? [] : path.split("/");
	return (
		<nav aria-label="Folder path">
			<Stack direction="row" gap="sm">
				<Button intent="neutral" variant="text" onClick={() => onOpen("")} aria-current={path === "" ? "location" : undefined}>
					Server folder
				</Button>
				{parts.map((part, index) => {
					const target = parts.slice(0, index + 1).join("/");
					return (
						<Button
							key={target}
							intent="neutral"
							variant="text"
							onClick={() => onOpen(target)}
							aria-current={index === parts.length - 1 ? "location" : undefined}
						>
							{part}
						</Button>
					);
				})}
			</Stack>
		</nav>
	);
}

function Editor({ serverId, path, canWrite, onDirtyChange }: { serverId: string; path: string; canWrite: boolean; onDirtyChange: (dirty: boolean) => void }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const query = useQuery({ queryKey: [...queryKeys.servers.files(serverId, path), "content"], queryFn: () => filesApi.read(serverId, path), retry: false });
	const [draft, setDraft] = useState<string | null>(null);
	const [stale, setStale] = useState(false);
	const content = draft ?? query.data?.content ?? "";
	const dirty = draft !== null && draft !== query.data?.content;
	const change = (next: string | null): void => {
		setDraft(next);
		onDirtyChange(next !== null && next !== query.data?.content);
	};
	const save = useMutation({
		mutationFn: () => filesApi.write(serverId, path, content, query.data?.modified_at ?? 0),
		onSuccess: async () => {
			toast({ title: "File saved", tone: "success" });
			setStale(false);
			await client.invalidateQueries({ queryKey: queryKeys.servers.files(serverId, path) });
			change(null);
		},
		onError: (error) => {
			if (error instanceof ApiError && error.code === "stale_file") {
				setStale(true);
				return;
			}
			fail("Could not save the file", error);
		},
	});

	if (query.isPending) {
		return (
			<div role="status" aria-label="Loading file">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError) {
		const error =
			query.error instanceof ApiError && query.error.status === 415
				? "This file is binary or not UTF-8 text, so it cannot be edited here. Download it instead."
				: describeError(query.error).message;
		return <ErrorState message={error} onRetry={() => void query.refetch()} />;
	}
	return (
		<Stack>
			<Stack direction="row" gap="sm">
				<strong>{path}</strong>
				<Text as="span" tone="muted">
					{formatBytes(query.data.size_bytes)}
				</Text>
				{dirty ? <span role="status">Unsaved changes</span> : null}
			</Stack>
			{stale ? (
				<Alert
					tone="error"
					action={
						<Button
							intent="neutral"
							onClick={() => {
								setStale(false);
								change(null);
								void query.refetch();
							}}
						>
							Reload and discard my edit
						</Button>
					}
				>
					The file changed on the host after you opened it. Reload it to see the new content; your edit is kept until you do.
				</Alert>
			) : null}
			<RawFileEditor label={`Contents of ${path}`} value={content} language={languageOf(path)} readOnly={!canWrite} onChange={(next) => change(next)} />
			{canWrite ? (
				<Stack direction="row" gap="sm">
					<Button variant="filled" pending={save.isPending} disabled={!dirty} onClick={() => save.mutate()}>
						Save file
					</Button>
					<Button intent="neutral" disabled={!dirty} onClick={() => change(null)}>
						Discard changes
					</Button>
				</Stack>
			) : null}
		</Stack>
	);
}

function NameDialog({
	title,
	label,
	initial,
	action,
	open,
	onOpenChange,
	onSubmit,
}: {
	title: string;
	label: string;
	initial: string;
	action: string;
	open: boolean;
	onOpenChange: (open: boolean) => void;
	onSubmit: (value: string) => Promise<void>;
}) {
	const [value, setValue] = useState(initial);
	const [pending, setPending] = useState(false);
	const submit = async (): Promise<void> => {
		setPending(true);
		try {
			await onSubmit(value.trim());
			onOpenChange(false);
		} catch {
			// The caller reported the failure
		} finally {
			setPending(false);
		}
	};
	return (
		<Dialog
			open={open}
			onOpenChange={onOpenChange}
			title={title}
			footer={
				<>
					<DialogClose asChild>
						<Button intent="neutral">Cancel</Button>
					</DialogClose>
					<Button variant="filled" pending={pending} disabled={value.trim() === ""} onClick={() => void submit()}>
						{action}
					</Button>
				</>
			}
		>
			<TextField label={label} value={value} onChange={(event) => setValue(event.target.value)} autoComplete="off" spellCheck={false} />
		</Dialog>
	);
}

export interface FilesTabProps {
	serverId: string;
	canWrite: boolean;
	onDirtyChange: (dirty: boolean) => void;
}

/** Browse, edit, upload, download, rename and delete files of the server's folder. */
export function FilesTab({ serverId, canWrite, onDirtyChange }: FilesTabProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [directory, setDirectory] = useState("");
	const [selected, setSelected] = useState<string | null>(null);
	const [dirty, setDirty] = useState(false);
	const [waiting, setWaiting] = useState<(() => void) | null>(null);
	const [creating, setCreating] = useState(false);
	const [renaming, setRenaming] = useState<FileEntry | null>(null);
	const [replace, setReplace] = useState(false);
	const [progress, setProgress] = useState<number | null>(null);
	const picker = useRef<HTMLInputElement>(null);
	const reportDirty = useEffectEvent(onDirtyChange);
	useEffect(() => () => reportDirty(false), []);

	const listing = useQuery({ queryKey: queryKeys.servers.files(serverId, directory), queryFn: () => filesApi.list(serverId, directory), retry: false });
	const refresh = (): void => void client.invalidateQueries({ queryKey: ["servers", "detail", serverId, "files"] });
	const setEditorDirty = (next: boolean): void => {
		setDirty(next);
		onDirtyChange(next);
	};
	/** Runs `action` now, or after the user agreed to drop unsaved edits. */
	const guarded = (action: () => void): void => {
		if (dirty) {
			setWaiting(() => action);
		} else {
			action();
		}
	};

	const upload = useMutation({
		mutationFn: async (file: File) => {
			setProgress(0);
			await filesApi.upload(serverId, joinPath(directory, file.name), file, replace, setProgress);
		},
		onSuccess: () => {
			toast({ title: "File uploaded", tone: "success" });
			refresh();
		},
		onError: (error) => fail("Could not upload the file", error),
		onSettled: () => setProgress(null),
	});
	const remove = useMutation({
		mutationFn: (entry: FileEntry) => filesApi.remove(serverId, joinPath(directory, entry.name), entry.kind === "dir"),
		onSuccess: (_, entry) => {
			if (selected === joinPath(directory, entry.name)) {
				setSelected(null);
				setEditorDirty(false);
			}
			refresh();
		},
		onError: (error) => {
			fail("Could not delete", error);
			throw error;
		},
	});
	const download = async (entry: FileEntry): Promise<void> => {
		try {
			window.location.assign(await filesApi.downloadUrl(serverId, joinPath(directory, entry.name)));
		} catch (error) {
			fail("Could not start the download", error);
		}
	};
	const repair = useMutation({
		mutationFn: () => filesApi.repairPermissions(serverId),
		onSuccess: (result) =>
			toast({
				title: "Permissions repaired",
				description: `${result.fixed} fixed, ${result.failed} could not be fixed.`,
				tone: result.failed > 0 ? "warning" : "success",
			}),
		onError: (error) => fail("Could not repair permissions", error),
	});

	const open = (path: string): void =>
		guarded(() => {
			setDirectory(path);
			setSelected(null);
			setEditorDirty(false);
		});

	return (
		<Section
			title="Files"
			actions={
				canWrite ? (
					<Stack direction="row" gap="sm">
						<Button intent="neutral" startIcon={<MdCreateNewFolder aria-hidden="true" />} onClick={() => setCreating(true)}>
							New folder
						</Button>
						<Button
							intent="neutral"
							startIcon={<MdUploadFile aria-hidden="true" />}
							pending={upload.isPending}
							onClick={() => picker.current?.click()}
						>
							Upload
						</Button>
						<Button intent="neutral" pending={repair.isPending} onClick={() => repair.mutate()}>
							Repair permissions
						</Button>
					</Stack>
				) : null
			}
		>
			<input
				ref={picker}
				type="file"
				className="gw-sr-only"
				tabIndex={-1}
				aria-label="Choose a file to upload"
				onChange={(event) => {
					const file = event.target.files?.[0];
					event.target.value = "";
					if (file) {
						upload.mutate(file);
					}
				}}
			/>
			{canWrite ? <Switch label="Replace files that already exist when uploading" checked={replace} onCheckedChange={setReplace} /> : null}
			{progress !== null ? <ProgressBar label="Upload progress" max={1} value={progress} /> : null}
			<Crumbs path={directory} onOpen={open} />
			<div className={classes.split}>
				<Card>
					{listing.isPending ? (
						<div role="status" aria-label="Loading files">
							<Skeleton shape="block" />
						</div>
					) : listing.isError ? (
						<ErrorState message={describeError(listing.error).message} onRetry={() => void listing.refetch()} retryPending={listing.isFetching} />
					) : (
						<>
							<ul className={classes.fileList} aria-label={`Files in ${directory || "the server folder"}`}>
								{directory !== "" ? (
									<li className={classes.fileRow}>
										<button type="button" className={classes.fileButton} onClick={() => open(parentOf(directory))}>
											<MdArrowUpward aria-hidden="true" /> Up one folder
										</button>
									</li>
								) : null}
								{listing.data.entries.map((entry) => {
									const path = joinPath(directory, entry.name);
									const isDir = entry.kind === "dir";
									return (
										<li key={entry.name} className={classes.fileRow}>
											<button
												type="button"
												className={classes.fileButton}
												aria-current={selected === path ? "true" : undefined}
												disabled={entry.kind !== "file" && !isDir}
												onClick={() =>
													isDir
														? open(path)
														: guarded(() => {
																setSelected(path);
																setEditorDirty(false);
															})
												}
											>
												{isDir ? <MdFolder aria-hidden="true" /> : <MdDescription aria-hidden="true" />}
												<span className={classes.fileText}>
													<span className={classes.fileName}>{entry.name}</span>
													{entry.kind === "file" ? <span className={classes.size}>{formatBytes(entry.size_bytes)}</span> : null}
												</span>
											</button>
											{entry.kind === "file" ? (
												<IconButton label={`Download ${entry.name}`} intent="neutral" onClick={() => void download(entry)}>
													<MdDownload />
												</IconButton>
											) : null}
											{canWrite && (entry.kind === "file" || isDir) ? (
												<>
													<IconButton label={`Rename ${entry.name}`} intent="neutral" onClick={() => setRenaming(entry)}>
														<MdDriveFileRenameOutline />
													</IconButton>
													<ConfirmDestructive
														trigger={
															<IconButton label={`Delete ${entry.name}`} intent="error">
																<MdDelete />
															</IconButton>
														}
														targetName={entry.name}
														verb="Delete"
														requireTyping={isDir}
														consequences={
															isDir
																? "The folder and everything in it are deleted from the host."
																: "The file is deleted from the host."
														}
														onConfirm={() => remove.mutateAsync(entry)}
													/>
												</>
											) : null}
										</li>
									);
								})}
							</ul>
							{listing.data.entries.length === 0 ? <EmptyState level={3} title="Empty folder" description="This folder has no files." /> : null}
							{listing.data.truncated ? <Text tone="muted">Only the first entries are shown.</Text> : null}
							{listing.data.skipped > 0 ? <Text tone="muted">{listing.data.skipped} entries with unusable names are hidden.</Text> : null}
						</>
					)}
				</Card>
				<Card>
					{selected ? (
						<Editor key={selected} serverId={serverId} path={selected} canWrite={canWrite} onDirtyChange={setEditorDirty} />
					) : (
						<Text tone="muted">Choose a file to view or edit it.</Text>
					)}
				</Card>
			</div>
			{creating ? (
				<NameDialog
					title="New folder"
					label="Folder name"
					initial=""
					action="Create"
					open
					onOpenChange={setCreating}
					onSubmit={async (name) => {
						try {
							await filesApi.mkdir(serverId, joinPath(directory, name));
							refresh();
						} catch (error) {
							fail("Could not create the folder", error);
							throw error;
						}
					}}
				/>
			) : null}
			{renaming ? (
				<NameDialog
					title={`Rename ${renaming.name}`}
					label="New name"
					initial={renaming.name}
					action="Rename"
					open
					onOpenChange={(next) => !next && setRenaming(null)}
					onSubmit={async (name) => {
						try {
							await filesApi.rename(serverId, joinPath(directory, renaming.name), joinPath(directory, name));
							refresh();
						} catch (error) {
							fail("Could not rename", error);
							throw error;
						}
					}}
				/>
			) : null}
			<AlertDialog
				open={waiting !== null}
				onOpenChange={(next) => !next && setWaiting(null)}
				title="Discard unsaved changes?"
				description="The open file has changes that were not saved."
				cancelLabel="Keep editing"
				actionLabel="Discard"
				actionIntent="error"
				onAction={() => {
					const next = waiting;
					setWaiting(null);
					next?.();
				}}
			/>
		</Section>
	);
}
