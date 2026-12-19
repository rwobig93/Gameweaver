import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { MdDelete, MdEdit } from "react-icons/md";
import {
	Badge,
	Button,
	ConfirmDestructive,
	Dialog,
	DialogClose,
	EmptyState,
	ErrorState,
	Field,
	IconButton,
	ProgressBar,
	Skeleton,
	Switch,
	TextField,
	useToast,
} from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type GameFile, gamesApi } from "./api";
import classes from "./Games.module.css";

export interface VersionFilesDialogProps {
	gameId: string;
	trigger: ReactNode;
}

function size(bytes: number): string {
	if (bytes < 1024) {
		return `${bytes} B`;
	}
	const units = ["KiB", "MiB", "GiB", "TiB"];
	let value = bytes / 1024;
	let unit = 0;
	while (value >= 1024 && unit < units.length - 1) {
		value /= 1024;
		unit += 1;
	}
	return `${value.toFixed(1)} ${units[unit]}`;
}

interface EditFormProps {
	file: GameFile;
	onSave: (changes: { version: string; notes: string }) => void;
	pending: boolean;
}

function EditForm({ file, onSave, pending }: EditFormProps) {
	const [version, setVersion] = useState(file.version);
	const [notes, setNotes] = useState(file.notes);
	const versionError = version.trim() === "" ? "Enter a version" : undefined;
	return (
		<form
			className={classes.form}
			onSubmit={(event) => {
				event.preventDefault();
				if (!versionError) {
					onSave({ version: version.trim(), notes });
				}
			}}
		>
			<TextField label="Version" value={version} error={versionError} onChange={(e) => setVersion(e.target.value)} />
			<TextField label="Notes" value={notes} onChange={(e) => setNotes(e.target.value)} />
			<div className={classes.controls}>
				<Button type="submit" variant="filled" pending={pending} disabled={Boolean(versionError)}>
					Save
				</Button>
				<DialogClose asChild>
					<Button intent="secondary">Cancel</Button>
				</DialogClose>
			</div>
		</form>
	);
}

/** Add, edit, delete and select the version files of a manual game; an upload shows its progress and the hash the server computed. */
export function VersionFilesDialog({ gameId, trigger }: VersionFilesDialogProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [open, setOpen] = useState(false);
	const [editing, setEditing] = useState<GameFile | null>(null);
	const [version, setVersion] = useState("");
	const [notes, setNotes] = useState("");
	const [makeCurrent, setMakeCurrent] = useState(true);
	const [file, setFile] = useState<File | null>(null);
	const [progress, setProgress] = useState<number | null>(null);
	const [uploaded, setUploaded] = useState<GameFile | null>(null);
	const [uploadError, setUploadError] = useState<string | null>(null);

	const files = useQuery({ queryKey: queryKeys.catalogue.files(gameId), queryFn: () => gamesApi.files(gameId), enabled: open });

	const refresh = () => {
		void client.invalidateQueries({ queryKey: queryKeys.catalogue.files(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalogue.versions(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalogue.game(gameId) });
	};
	const failed = (title: string) => (error: unknown) => {
		const described = describeError(error);
		toast({ title, description: described.message, tone: "error", ...(described.requestId ? { copyText: described.requestId } : {}) });
	};

	const upload = useMutation({
		mutationFn: (input: File) => gamesApi.upload(gameId, { version: version.trim(), notes, makeCurrent, file: input }, setProgress),
		onSuccess: (stored) => {
			setUploaded(stored);
			setUploadError(null);
			setVersion("");
			setNotes("");
			setFile(null);
			refresh();
		},
		onError: (error) => setUploadError(describeError(error).message),
		onSettled: () => setProgress(null),
	});
	const setCurrent = useMutation({
		mutationFn: (target: GameFile) => gamesApi.patchFile(gameId, target.id, { current: true }),
		onSuccess: refresh,
		onError: failed("Could not set the current file"),
	});
	const edit = useMutation({
		mutationFn: (changes: { version: string; notes: string }) => gamesApi.patchFile(gameId, editing?.id ?? "", changes),
		onSuccess: () => {
			setEditing(null);
			refresh();
		},
		onError: failed("Could not save the file"),
	});
	const remove = useMutation({
		mutationFn: (target: GameFile) => gamesApi.deleteFile(gameId, target.id),
		onSuccess: refresh,
		onError: (error) => {
			failed("Could not delete the file")(error);
			throw error;
		},
	});

	const versionError = version.trim() === "" ? "Enter the version this file carries" : undefined;
	const canUpload = file !== null && !versionError;

	return (
		<>
			<Dialog
				open={open}
				onOpenChange={(next) => {
					setOpen(next);
					if (!next) {
						setUploaded(null);
						setUploadError(null);
					}
				}}
				trigger={trigger}
				title="Version files"
				description="Servers of this game install the current file. Each upload is hashed by the server."
			>
				<div className={classes.section}>
					{files.isPending ? (
						<div role="status" aria-label="Loading files">
							<Skeleton shape="block" />
						</div>
					) : files.isError ? (
						<ErrorState message={describeError(files.error).message} onRetry={() => void files.refetch()} />
					) : files.data.length === 0 ? (
						<EmptyState title="No files" description="Upload the first version file below." />
					) : (
						<div className={classes.tableWrap}>
							<table className={classes.table}>
								<caption className="gw-sr-only">Version files</caption>
								<thead>
									<tr>
										<th scope="col">Version</th>
										<th scope="col">File</th>
										<th scope="col">Size</th>
										<th scope="col">SHA-256</th>
										<th scope="col">Actions</th>
									</tr>
								</thead>
								<tbody>
									{files.data.map((entry) => (
										<tr key={entry.id}>
											<th scope="row">
												{entry.version} {entry.is_current ? <Badge tone="success">Current</Badge> : null}
												{entry.notes ? <div>{entry.notes}</div> : null}
											</th>
											<td>{entry.filename}</td>
											<td>{size(entry.size)}</td>
											<td className={classes.hash}>{entry.sha256}</td>
											<td>
												<span className={classes.rowActions}>
													{entry.is_current ? null : (
														<Button
															intent="secondary"
															aria-label={`Set ${entry.version} as current`}
															pending={setCurrent.isPending && setCurrent.variables?.id === entry.id}
															onClick={() => setCurrent.mutate(entry)}
														>
															Set current
														</Button>
													)}
													<IconButton label={`Edit ${entry.version}`} intent="secondary" onClick={() => setEditing(entry)}>
														<MdEdit />
													</IconButton>
													<ConfirmDestructive
														targetName={entry.version}
														verb="Delete"
														consequences={`Version ${entry.version} (${entry.filename}) is removed from the catalogue and from disk.`}
														onConfirm={() => remove.mutateAsync(entry)}
														trigger={
															<IconButton label={`Delete ${entry.version}`} intent="error">
																<MdDelete />
															</IconButton>
														}
													/>
												</span>
											</td>
										</tr>
									))}
								</tbody>
							</table>
						</div>
					)}

					<form
						className={classes.form}
						onSubmit={(event) => {
							event.preventDefault();
							if (file && canUpload) {
								setUploaded(null);
								upload.mutate(file);
							}
						}}
					>
						<h3>Upload a file</h3>
						<TextField
							label="Version"
							value={version}
							error={version === "" ? undefined : versionError}
							onChange={(e) => setVersion(e.target.value)}
						/>
						<TextField label="Notes" value={notes} onChange={(e) => setNotes(e.target.value)} />
						<Field label="File" hint="A server archive (zip or tar.gz) or a single binary or jar">
							{(control) => <input {...control} type="file" onChange={(event) => setFile(event.target.files?.[0] ?? null)} />}
						</Field>
						<Switch label="Make this the current file" checked={makeCurrent} onCheckedChange={setMakeCurrent} />
						{progress !== null ? <ProgressBar label="Upload progress" value={Math.round(progress * 100)} max={100} /> : null}
						{uploadError ? (
							<p role="alert" className={classes.alert}>
								{uploadError}
							</p>
						) : null}
						{uploaded ? (
							<p role="status">
								Uploaded {uploaded.filename}. SHA-256 computed by the server: <span className={classes.hash}>{uploaded.sha256}</span>
							</p>
						) : null}
						<div>
							<Button type="submit" variant="filled" pending={upload.isPending} disabled={!canUpload}>
								Upload
							</Button>
						</div>
					</form>
				</div>
			</Dialog>
			{editing ? (
				<Dialog open title={`Edit version ${editing.version}`} onOpenChange={(next) => !next && setEditing(null)}>
					<EditForm file={editing} pending={edit.isPending} onSave={(changes) => edit.mutate(changes)} />
				</Dialog>
			) : null}
		</>
	);
}
