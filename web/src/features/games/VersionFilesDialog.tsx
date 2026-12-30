import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { MdDelete, MdEdit } from "react-icons/md";
import { SimpleTable } from "@/components/data";
import { Stack } from "@/components/layout";
import {
	Alert,
	Badge,
	Button,
	ConfirmDestructive,
	Dialog,
	DialogClose,
	EmptyState,
	ErrorState,
	FileInput,
	IconButton,
	ProgressBar,
	Select,
	Skeleton,
	Switch,
	Text,
	TextField,
	useToast,
} from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type GameFile, gamesApi, type UploadInput } from "./api";
import classes from "./Games.module.css";

export interface VersionFilesDialogProps {
	gameId: string;
	trigger: ReactNode;
}

const ALL_HOSTS = "all";
const OS_LABELS: Record<string, string> = { windows: "Windows", linux: "Linux" };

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
			onSubmit={(event) => {
				event.preventDefault();
				if (!versionError) {
					onSave({ version: version.trim(), notes });
				}
			}}
		>
			<Stack>
				<TextField label="Version" value={version} error={versionError} onChange={(e) => setVersion(e.target.value)} />
				<TextField label="Notes" value={notes} onChange={(e) => setNotes(e.target.value)} />
				<Stack direction="row" gap="sm">
					<Button type="submit" variant="filled" pending={pending} disabled={Boolean(versionError)}>
						Save
					</Button>
					<DialogClose asChild>
						<Button intent="neutral">Cancel</Button>
					</DialogClose>
				</Stack>
			</Stack>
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
	const [os, setOs] = useState<UploadInput["os"]>("");
	const [makeCurrent, setMakeCurrent] = useState(true);
	const [file, setFile] = useState<File | null>(null);
	const [progress, setProgress] = useState<number | null>(null);
	const [uploaded, setUploaded] = useState<GameFile | null>(null);
	const [uploadError, setUploadError] = useState<string | null>(null);

	const files = useQuery({ queryKey: queryKeys.catalog.files(gameId), queryFn: () => gamesApi.files(gameId), enabled: open });

	const refresh = () => {
		void client.invalidateQueries({ queryKey: queryKeys.catalog.files(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalog.versions(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalog.game(gameId) });
	};
	const failed = (title: string) => (error: unknown) => {
		const described = describeError(error);
		toast({ title, description: described.message, tone: "error", ...(described.requestId ? { copyText: described.requestId } : {}) });
	};

	const upload = useMutation({
		mutationFn: (input: File) => gamesApi.upload(gameId, { version: version.trim(), notes, os, makeCurrent, file: input }, setProgress),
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
				size="lg"
				description="Servers of this game install the current file. Each upload is hashed by the server."
			>
				<Stack>
					{files.isPending ? (
						<div role="status" aria-label="Loading files">
							<Skeleton shape="block" />
						</div>
					) : files.isError ? (
						<ErrorState message={describeError(files.error).message} onRetry={() => void files.refetch()} />
					) : files.data.length === 0 ? (
						<EmptyState level={3} title="No files" description="Upload the first version file below." />
					) : (
						<SimpleTable
							caption="Version files"
							rows={files.data}
							rowKey={(entry) => entry.id}
							columns={[
								{
									id: "version",
									header: "Version",
									primary: true,
									cell: (entry) => (
										<Stack gap="sm">
											<span>
												{entry.version} {entry.is_current ? <Badge tone="success">Current</Badge> : null}{" "}
												{entry.os ? <Badge>{OS_LABELS[entry.os] ?? entry.os}</Badge> : null}
											</span>
											{entry.notes ? (
												<Text as="span" tone="muted" size="sm">
													{entry.notes}
												</Text>
											) : null}
										</Stack>
									),
								},
								{
									id: "file",
									header: "File and SHA-256",
									cell: (entry) => (
										<>
											<span>{entry.filename}</span>{" "}
											<Text as="span" tone="muted" size="sm">
												{size(entry.size)}
											</Text>
											<span className={classes.hash}>{entry.sha256}</span>
										</>
									),
								},
								{
									id: "actions",
									header: "Actions",
									hideHeader: true,
									align: "end",
									cell: (entry) => (
										<div className={classes.fileActions}>
											{entry.is_current ? null : (
												<Button
													intent="neutral"
													aria-label={`Set ${entry.version}${entry.os ? ` for ${OS_LABELS[entry.os] ?? entry.os}` : ""} as current`}
													pending={setCurrent.isPending && setCurrent.variables?.id === entry.id}
													onClick={() => setCurrent.mutate(entry)}
												>
													Set current
												</Button>
											)}
											<div>
												<IconButton label={`Edit ${entry.version}`} intent="neutral" onClick={() => setEditing(entry)}>
													<MdEdit />
												</IconButton>
												<ConfirmDestructive
													targetName={entry.version}
													verb="Delete"
													consequences={`Version ${entry.version} (${entry.filename}) is removed from the catalog and from disk.`}
													onConfirm={() => remove.mutateAsync(entry)}
													trigger={
														<IconButton label={`Delete ${entry.version}`} intent="error">
															<MdDelete />
														</IconButton>
													}
												/>
											</div>
										</div>
									),
								},
							]}
						/>
					)}

					<form
						onSubmit={(event) => {
							event.preventDefault();
							if (file && canUpload) {
								setUploaded(null);
								upload.mutate(file);
							}
						}}
					>
						<Stack>
							<h3 className={classes.subheading}>Upload a file</h3>
							<TextField
								label="Version"
								value={version}
								error={version === "" ? undefined : versionError}
								onChange={(e) => setVersion(e.target.value)}
							/>
							<TextField label="Notes" value={notes} onChange={(e) => setNotes(e.target.value)} />
							<FileInput
								label="File"
								hint="A server archive (zip, tar.gz or tar.xz) or a single binary or jar"
								onChange={(event) => setFile(event.target.files?.[0] ?? null)}
							/>
							<Select
								label="Hosts"
								showLabel
								value={os || ALL_HOSTS}
								options={[{ value: ALL_HOSTS, label: "All" }, ...Object.entries(OS_LABELS).map(([value, label]) => ({ value, label }))]}
								onValueChange={(value) => setOs(value === "windows" || value === "linux" ? value : "")}
							/>
							<Switch label="Make this the current file" checked={makeCurrent} onCheckedChange={setMakeCurrent} />
							{progress !== null ? <ProgressBar label="Upload progress" value={Math.round(progress * 100)} max={100} /> : null}
							{uploadError ? <Alert tone="error">{uploadError}</Alert> : null}
							{uploaded ? (
								<Text role="status">
									Uploaded {uploaded.filename}. SHA-256 computed by the server: <span className={classes.hash}>{uploaded.sha256}</span>
								</Text>
							) : null}
							<Stack direction="row" gap="sm">
								<Button type="submit" variant="filled" pending={upload.isPending} disabled={!canUpload}>
									Upload
								</Button>
							</Stack>
						</Stack>
					</form>
				</Stack>
			</Dialog>
			{editing ? (
				<Dialog open title={`Edit version ${editing.version}`} onOpenChange={(next) => !next && setEditing(null)}>
					<EditForm file={editing} pending={edit.isPending} onSave={(changes) => edit.mutate(changes)} />
				</Dialog>
			) : null}
		</>
	);
}
