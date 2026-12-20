import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useMemo, useState } from "react";
import { Badge, Button, ConfirmDestructive, ErrorState, Skeleton, Tabs, TextField, useToast } from "@/components/ui";
import { gamesApi } from "@/features/games/api";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { downloadJson } from "@/lib/download";
import { type Profile, profilesApi } from "./api";
import { ConfigEditor } from "./ConfigEditor";
import { DiscoveryReview } from "./DiscoveryReview";
import { type ConfigRow, DefinitionEdit, itemRowOfLocation, type Overlay, parseIssue, type Resolved } from "./definition";
import { ImportExportDialog } from "./ImportExportDialog";
import classes from "./ProfileDetail.module.css";
import { RawFileEditor } from "./RawFileEditor";
import { ResourceList } from "./ResourceList";
import { StartupEditor, StartupOptions } from "./StartupEditor";
import shared from "./shared.module.css";

export const PROFILE_TABS = ["config", "expert", "startup", "transfer"] as const;
export type ProfileTab = (typeof PROFILE_TABS)[number];

export interface ProfileDetailProps {
	profileId: string;
	tab: ProfileTab;
	onTabChange: (tab: ProfileTab) => void;
	/** Reports whether there are unsaved changes, so the page can guard navigation. */
	onDirtyChange?: (dirty: boolean) => void;
	/** Called after the profile was deleted. */
	onDeleted?: () => void;
	/** Called with the id of a clone. */
	onCloned?: (id: string) => void;
}

interface SaveProblem {
	message: string;
	requestId?: string;
	conflict: boolean;
	locations: { location: string; text: string }[];
}

function problemOf(error: unknown): SaveProblem {
	const described = describeError(error);
	const issue = parseIssue(described.message);
	return {
		message: described.message,
		...(described.requestId ? { requestId: described.requestId } : {}),
		conflict: error instanceof ApiError && error.code === "version_conflict",
		locations: issue ? [issue] : [],
	};
}

interface DocumentEditorProps {
	document: unknown;
	onApply: (document: unknown) => void;
}

function DocumentEditor({ document, onApply }: DocumentEditorProps) {
	const initial = useMemo(() => JSON.stringify(document, null, 2), [document]);
	const [text, setText] = useState(initial);
	const [problem, setProblem] = useState<string | null>(null);

	const [basis, setBasis] = useState(initial);
	if (basis !== initial) {
		setBasis(initial);
		setText(initial);
	}

	return (
		<div className={shared.stack}>
			<RawFileEditor label="Profile document (JSON)" language="json" value={text} onChange={setText} />
			{problem ? (
				<p role="alert" className={classes.alert}>
					{problem}
				</p>
			) : null}
			<div>
				<Button
					disabled={text === initial}
					onClick={() => {
						try {
							const parsed: unknown = JSON.parse(text);
							if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
								setProblem("The document must be a JSON object");
								return;
							}
							setProblem(null);
							onApply(parsed);
						} catch (error) {
							setProblem(error instanceof Error ? `Not valid JSON: ${error.message}` : "Not valid JSON");
						}
					}}
				>
					Apply JSON to the draft
				</Button>
			</div>
		</div>
	);
}

/** A profile with its Config, Expert, Startup and Import and export tabs; changes stay a draft until Save. */
export function ProfileDetail({ profileId, tab, onTabChange, onDirtyChange, onDeleted, onCloned }: ProfileDetailProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [edited, setEdited] = useState<unknown>(undefined);
	const [editedName, setEditedName] = useState<string | undefined>(undefined);
	const [problem, setProblem] = useState<SaveProblem | null>(null);

	const profileQuery = useQuery({ queryKey: queryKeys.catalogue.profile(profileId), queryFn: () => profilesApi.get(profileId) });
	const profile = profileQuery.data;
	const isDefault = profile?.kind === "default";
	const gameQuery = useQuery({
		queryKey: queryKeys.catalogue.game(profile?.game_id ?? ""),
		queryFn: () => gamesApi.get(profile?.game_id ?? ""),
		enabled: Boolean(profile),
	});
	const previewQuery = useQuery({
		queryKey: queryKeys.catalogue.preview(profile?.game_id ?? "", profileId),
		queryFn: () => profilesApi.preview(profile?.game_id ?? "", profileId),
		enabled: Boolean(profile) && !isDefault,
	});

	const stored = profile?.definition;
	const documentDirty = edited !== undefined && JSON.stringify(edited) !== JSON.stringify(stored);
	const nameDirty = editedName !== undefined && editedName.trim() !== profile?.name;
	const dirty = documentDirty || nameDirty;
	useEffect(() => onDirtyChange?.(dirty), [dirty, onDirtyChange]);

	const doc = edited ?? stored;
	const definition = useMemo(() => DefinitionEdit.asDefinition(doc), [doc]);
	const overlay = useMemo(() => DefinitionEdit.asOverlay(doc), [doc]);

	const save = useMutation({
		mutationFn: (changes: { reviewed?: boolean }) =>
			profilesApi.save(profile as Profile, {
				...(nameDirty && editedName !== undefined ? { name: editedName.trim() } : {}),
				...(documentDirty ? { document: edited } : {}),
				...(changes.reviewed ? { reviewed: true } : {}),
			}),
		onSuccess: (updated) => {
			client.setQueryData(queryKeys.catalogue.profile(profileId), updated);
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.profiles() });
			void client.invalidateQueries({ queryKey: ["catalogue", "preview"] });
			setEdited(undefined);
			setEditedName(undefined);
			setProblem(null);
			toast({ title: "Profile saved", tone: "success" });
		},
		onError: (error) => setProblem(problemOf(error)),
	});

	const remove = useMutation({
		mutationFn: () => profilesApi.remove(profileId),
		onSuccess: () => {
			setEdited(undefined);
			setEditedName(undefined);
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.profiles() });
			onDeleted?.();
		},
		onError: (error) => {
			const described = describeError(error);
			toast({
				title: "Could not delete the profile",
				description: described.message,
				tone: "error",
				...(described.requestId ? { copyText: described.requestId } : {}),
			});
			throw error;
		},
	});

	const clone = useMutation({
		mutationFn: () => profilesApi.clone(profileId),
		onSuccess: (copy) => {
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.profiles() });
			toast({ title: "Profile cloned", description: copy.name, tone: "success" });
			onCloned?.(copy.id);
		},
		onError: (error) => toast({ title: "Could not clone the profile", description: describeError(error).message, tone: "error" }),
	});

	if (profileQuery.isPending) {
		return (
			<div className={classes.page} role="status" aria-label="Loading profile">
				<Skeleton shape="block" />
				<Skeleton shape="block" />
			</div>
		);
	}
	if (profileQuery.isError || !profile) {
		const described = describeError(profileQuery.error);
		return (
			<ErrorState
				message={described.message}
				{...(described.requestId ? { requestId: described.requestId } : {})}
				onRetry={() => void profileQuery.refetch()}
			/>
		);
	}

	const resolved: Resolved | undefined = previewQuery.data?.resolved;
	const issueRows = new Map<string, string>();
	if (isDefault) {
		for (const entry of problem?.locations ?? []) {
			const row = itemRowOfLocation(entry.location, definition);
			if (row) {
				issueRows.set(row, entry.text);
			}
		}
	}

	const setDoc = (next: unknown) => setEdited(next);
	const rows: ConfigRow[] = isDefault ? DefinitionEdit.rowsOfDefinition(definition) : resolved ? DefinitionEdit.rowsOfResolved(resolved, overlay) : [];

	const config = isDefault ? (
		<ConfigEditor rows={rows} errors={issueRows} onChange={(row, value) => setDoc(DefinitionEdit.setDefinitionValue(definition, row, value))} />
	) : previewQuery.isPending ? (
		<Skeleton shape="block" />
	) : previewQuery.isError || !resolved ? (
		<ErrorState message={describeError(previewQuery.error).message} onRetry={() => void previewQuery.refetch()} />
	) : (
		<ConfigEditor
			rows={rows}
			onChange={(row, value) => setDoc(DefinitionEdit.setOverlayValue(overlay, row, value))}
			onReset={(row) => setDoc(DefinitionEdit.resetOverlayValue(overlay, row))}
		/>
	);

	const expert = (
		<div className={shared.stack}>
			{isDefault ? (
				<ResourceList resources={definition.resources} onChange={(resources) => setDoc({ ...definition, resources })} />
			) : (
				<p className={shared.muted}>Resources are defined by the game&apos;s default profile. This profile changes their settings in the Config tab.</p>
			)}
			<DocumentEditor document={doc} onApply={setDoc} />
		</div>
	);

	const startup = isDefault ? (
		<StartupEditor steps={definition.launch} onChange={(launch) => setDoc({ ...definition, launch })} />
	) : previewQuery.isPending ? (
		<Skeleton shape="block" />
	) : resolved ? (
		<StartupOptions
			steps={resolved.launch}
			overlay={overlay}
			onToggle={(step, option, enabled) => setDoc(DefinitionEdit.setOverlayOption(overlay as Overlay, step, option, enabled))}
		/>
	) : (
		<ErrorState message={describeError(previewQuery.error).message} onRetry={() => void previewQuery.refetch()} />
	);

	const transfer = (
		<div className={shared.row}>
			<Button
				onClick={async () => {
					const exported = await profilesApi.exportProfile(profile.id);
					downloadJson(exported.filename, exported.document);
				}}
			>
				Export profile
			</Button>
			<ImportExportDialog subject="profile" trigger={<Button>Import a profile</Button>} />
			<Button pending={clone.isPending} onClick={() => clone.mutate()}>
				Clone profile
			</Button>
			{!isDefault ? (
				<ConfirmDestructive
					targetName={profile.name}
					verb="Delete"
					requireTyping
					consequences="Servers that use this profile must be moved to another one first."
					onConfirm={() => remove.mutateAsync()}
					trigger={<Button intent="error">Delete profile</Button>}
				/>
			) : null}
		</div>
	);

	return (
		<div className={classes.page}>
			<div className={classes.header}>
				<div className={classes.name}>
					<TextField
						label="Profile name"
						value={editedName ?? profile.name}
						maxLength={128}
						onChange={(event) => setEditedName(event.target.value)}
					/>
				</div>
				<Badge tone={isDefault ? "primary" : "info"}>
					{isDefault ? "Default profile" : profile.kind === "shared" ? "Shared profile" : "Server profile"}
				</Badge>
				{profile.review_required ? <Badge tone="warning">Needs review</Badge> : null}
				{gameQuery.data ? (
					<Link to="/games/$gameId" params={{ gameId: gameQuery.data.id }}>
						{gameQuery.data.name}
					</Link>
				) : null}
			</div>
			{profile.review_required ? (
				<div className={classes.note} role="note">
					This profile was converted from an original export. Check its settings, then mark it reviewed.{" "}
					<Button intent="secondary" disabled={dirty} pending={save.isPending} onClick={() => save.mutate({ reviewed: true })}>
						Mark as reviewed
					</Button>
				</div>
			) : null}
			{problem ? (
				<div className={classes.alert} role="alert">
					{problem.conflict
						? "This profile changed since you opened it. Reload to see the current version; your draft stays until you do."
						: problem.message}
					{problem.requestId ? <div>Request id: {problem.requestId}</div> : null}
					{problem.conflict ? (
						<Button
							intent="secondary"
							onClick={() => {
								setEdited(undefined);
								setEditedName(undefined);
								setProblem(null);
								void profileQuery.refetch();
							}}
						>
							Discard my changes and reload
						</Button>
					) : null}
				</div>
			) : null}
			{isDefault ? <DiscoveryReview gameId={profile.game_id} disabled={dirty} /> : null}
			<Tabs
				label="Profile sections"
				value={tab}
				onValueChange={(next) => {
					if ((PROFILE_TABS as readonly string[]).includes(next)) {
						onTabChange(next as ProfileTab);
					}
				}}
				tabs={[
					{ value: "config", label: "Config", content: config },
					{ value: "expert", label: "Expert", content: expert },
					{ value: "startup", label: "Startup", content: startup },
					{ value: "transfer", label: "Import and export", content: transfer },
				]}
			/>
			<div className={classes.saveBar}>
				<Button variant="filled" disabled={!dirty} pending={save.isPending} onClick={() => save.mutate({})}>
					Save
				</Button>
				<Button
					intent="secondary"
					disabled={!dirty || save.isPending}
					onClick={() => {
						setEdited(undefined);
						setEditedName(undefined);
						setProblem(null);
					}}
				>
					Discard changes
				</Button>
				<span role="status" aria-live="polite">
					{dirty ? "Unsaved changes" : "All changes saved"}
				</span>
			</div>
		</div>
	);
}
