import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import { MdArrowUpward, MdCreateNewFolder, MdDescription, MdDownload, MdFolder, MdUploadFile } from "react-icons/md";
import {
	AlertDialog,
	Button,
	ConfirmDestructive,
	Dialog,
	DialogClose,
	EmptyState,
	ErrorState,
	SectionHeader,
	Skeleton,
	Switch,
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
		<nav aria-label="Folder path" className={classes.row}>
			<Button intent="secondary" onClick={() => onOpen("")} aria-current={path === "" ? "location" : undefined}>
				Server folder
			</Button>
			{parts.map((part, index) => {
				const target = parts.slice(0, index + 1).join("/");
				return (
					<Button key={target} intent="secondary" onClick={() => onOpen(target)} aria-current={index === parts.length - 1 ? "location" : undefined}>
						{part}
					</Button>
				);
			})}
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
		<div className={classes.stack}>
			<div className={classes.row}>
				<strong>{path}</strong>
				<span className={classes.muted}>{formatBytes(query.data.size_bytes)}</span>
				{dirty ? <span role="status">Unsaved changes</span> : null}
			</div>
			{stale ? (
				<div className={classes.banner} role="alert">
					<span>The file changed on the host after you opened it. Reload it to see the new content; your edit is kept until you do.</span>
					<Button
						onClick={() => {
							setStale(false);
							change(null);
							void query.refetch();
						}}
					>
						Reload and discard my edit
					</Button>
				</div>
			) : null}
			<RawFileEditor label={`Contents of ${path}`} value={content} language={languageOf(path)} readOnly={!canWrite} onChange={(next) => change(next)} />
			{canWrite ? (
				<div className={classes.row}>
					<Button variant="filled" pending={save.isPending} disabled={!dirty} onClick={() => save.mutate()}>
						Save file
					</Button>
					<Button intent="secondary" disabled={!dirty} onClick={() => change(null)}>
						Discard changes
					</Button>
				</div>
			) : null}
		</div>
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
						<Button intent="secondary">Cancel</Button>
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
		<div className={classes.stack}>
			<SectionHeader
				title="Files"
				level={2}
				actions={
					canWrite ? (
						<div className={classes.row}>
							<Button startIcon={<MdCreateNewFolder aria-hidden="true" />} onClick={() => setCreating(true)}>
								New folder
							</Button>
							<Button startIcon={<MdUploadFile aria-hidden="true" />} pending={upload.isPending} onClick={() => picker.current?.click()}>
								Upload
							</Button>
							<Button intent="secondary" pending={repair.isPending} onClick={() => repair.mutate()}>
								Repair permissions
							</Button>
						</div>
					) : null
				}
			/>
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
			{progress !== null ? <progress aria-label="Upload progress" max={1} value={progress} /> : null}
			<Crumbs path={directory} onOpen={open} />
			<div className={classes.split}>
				<div>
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
									<li>
										<button type="button" className={classes.fileButton} onClick={() => open(parentOf(directory))}>
											<MdArrowUpward aria-hidden="true" /> Up one folder
										</button>
									</li>
								) : null}
								{listing.data.entries.map((entry) => {
									const path = joinPath(directory, entry.name);
									const isDir = entry.kind === "dir";
									return (
										<li key={entry.name} className={classes.row}>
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
												<span>{entry.name}</span>
												{entry.kind === "file" ? <span className={classes.size}>{formatBytes(entry.size_bytes)}</span> : null}
											</button>
											{entry.kind === "file" ? (
												<Button
													intent="secondary"
													aria-label={`Download ${entry.name}`}
													onClick={() => void download(entry)}
													startIcon={<MdDownload aria-hidden="true" />}
												>
													<span className="gw-sr-only">Download</span>
												</Button>
											) : null}
											{canWrite && (entry.kind === "file" || isDir) ? (
												<>
													<Button intent="secondary" aria-label={`Rename ${entry.name}`} onClick={() => setRenaming(entry)}>
														Rename
													</Button>
													<ConfirmDestructive
														trigger={
															<Button intent="error" aria-label={`Delete ${entry.name}`}>
																Delete
															</Button>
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
							{listing.data.entries.length === 0 ? <EmptyState title="Empty folder" description="This folder has no files." /> : null}
							{listing.data.truncated ? <p className={classes.muted}>Only the first entries are shown.</p> : null}
							{listing.data.skipped > 0 ? <p className={classes.muted}>{listing.data.skipped} entries with unusable names are hidden.</p> : null}
						</>
					)}
				</div>
				<div>
					{selected ? (
						<Editor key={selected} serverId={serverId} path={selected} canWrite={canWrite} onDirtyChange={setEditorDirty} />
					) : (
						<p className={classes.muted}>Choose a file to view or edit it.</p>
					)}
				</div>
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
		</div>
	);
}
