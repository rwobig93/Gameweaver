import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useMemo, useState } from "react";
import { ActionBar, PageHeader, type PageHeaderProps, PageLayout, Section, Stack } from "@/components/layout";
import { SystemList } from "@/components/status";
import { Alert, Badge, Button, Card, CodeBlock, ConfirmDestructive, ErrorState, Skeleton, Tabs, Text, TextField, useToast } from "@/components/ui";
import { gamesApi } from "@/features/games/api";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { downloadJson } from "@/lib/download";
import { type Profile, profilesApi } from "./api";
import { ConfigEditor } from "./ConfigEditor";
import { DiscoveryReview } from "./DiscoveryReview";
import { type ConfigRow, DefinitionEdit, itemRowOfLocation, type Overlay, parseIssues, type Resolved } from "./definition";
import { FromCatalogNotice } from "./FromCatalogNotice";
import { ImportExportDialog } from "./ImportExportDialog";
import { InstallSettings } from "./InstallSettings";
import classes from "./ProfileDetail.module.css";
import { ProfileWarnings } from "./ProfileWarnings";
import { RawFileEditor } from "./RawFileEditor";
import { ResourceList } from "./ResourceList";
import { StartupEditor, StartupOptions } from "./StartupEditor";
import { StopSettings } from "./StopSettings";
import { VariablesEditor } from "./VariablesEditor";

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
	/** Called with the id of a clone or of a shared profile made from this one. */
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
	return {
		message: described.message,
		...(described.requestId ? { requestId: described.requestId } : {}),
		conflict: error instanceof ApiError && error.code === "version_conflict",
		locations: parseIssues(described.message),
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
		<Section
			title="Profile document"
			footer={
				<Button
					intent="neutral"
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
			}
		>
			<RawFileEditor label="Profile document (JSON)" language="json" value={text} onChange={setText} />
			{problem ? <Alert tone="error">{problem}</Alert> : null}
		</Section>
	);
}

/** A profile with its Config, Expert, Startup and Import and export tabs; changes stay a draft until Save. */
export function ProfileDetail({ profileId, tab, onTabChange, onDirtyChange, onDeleted, onCloned }: ProfileDetailProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const mayChangeStop = useCan()("settings.manage");
	const [edited, setEdited] = useState<unknown>(undefined);
	const [editedName, setEditedName] = useState<string | undefined>(undefined);
	const [problem, setProblem] = useState<SaveProblem | null>(null);

	const profileQuery = useQuery({ queryKey: queryKeys.catalog.profile(profileId), queryFn: () => profilesApi.get(profileId) });
	const profile = profileQuery.data;
	const isDefault = profile?.kind === "default";
	const gameQuery = useQuery({
		queryKey: queryKeys.catalog.game(profile?.game_id ?? ""),
		queryFn: () => gamesApi.get(profile?.game_id ?? ""),
		enabled: Boolean(profile),
	});
	const previewQuery = useQuery({
		queryKey: queryKeys.catalog.preview(profile?.game_id ?? "", profileId),
		queryFn: () => profilesApi.preview(profile?.game_id ?? "", profileId),
		enabled: Boolean(profile) && !isDefault,
	});
	const inheritedQuery = useQuery({
		queryKey: queryKeys.catalog.preview(profile?.game_id ?? "", null),
		queryFn: () => profilesApi.preview(profile?.game_id ?? "", null),
		enabled: Boolean(profile) && !isDefault,
	});
	// The catalog writes the default profile of a linked game; the server refuses every other write
	const managedBy = gameQuery.data?.managed_by;
	const linked = isDefault && (managedBy === "catalog" || managedBy === "upstream");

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
			client.setQueryData(queryKeys.catalog.profile(profileId), updated);
			void client.invalidateQueries({ queryKey: queryKeys.catalog.profiles() });
			void client.invalidateQueries({ queryKey: ["catalog", "preview"] });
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
			void client.invalidateQueries({ queryKey: queryKeys.catalog.profiles() });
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
			void client.invalidateQueries({ queryKey: queryKeys.catalog.profiles() });
			toast({ title: "Profile cloned", description: copy.name, tone: "success" });
			onCloned?.(copy.id);
		},
		onError: (error) => toast({ title: "Could not clone the profile", description: describeError(error).message, tone: "error" }),
	});

	if (profileQuery.isPending || (isDefault && gameQuery.isLoading)) {
		return (
			<PageLayout>
				<Card role="status" aria-label="Loading profile">
					<Stack>
						<Skeleton shape="block" />
						<Skeleton shape="block" />
					</Stack>
				</Card>
			</PageLayout>
		);
	}
	if (profileQuery.isError || !profile) {
		const described = describeError(profileQuery.error);
		return (
			<PageLayout>
				<ErrorState
					message={described.message}
					{...(described.requestId ? { requestId: described.requestId } : {})}
					onRetry={() => void profileQuery.refetch()}
				/>
			</PageLayout>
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
		<ConfigEditor
			level={2}
			rows={rows}
			errors={issueRows}
			readOnly={linked}
			onChange={(row, value) => setDoc(DefinitionEdit.setDefinitionValue(definition, row, value))}
		/>
	) : previewQuery.isPending ? (
		<Card>
			<Skeleton shape="block" />
		</Card>
	) : previewQuery.isError || !resolved ? (
		<ErrorState message={describeError(previewQuery.error).message} onRetry={() => void previewQuery.refetch()} />
	) : (
		<Stack gap="lg">
			<VariablesEditor
				level={2}
				variables={resolved.variables}
				overlay={overlay}
				onChange={(name, value) => setDoc(DefinitionEdit.setVariable(overlay, name, value))}
			/>
			<ConfigEditor
				level={2}
				rows={rows}
				onChange={(row, value) => setDoc(DefinitionEdit.setOverlayValue(overlay, row, value))}
				onReset={(row) => setDoc(DefinitionEdit.resetOverlayValue(overlay, row))}
			/>
		</Stack>
	);

	const expert = (
		<Stack gap="lg">
			{isDefault ? (
				<ResourceList readOnly={linked} resources={definition.resources} onChange={(resources) => setDoc({ ...definition, resources })} />
			) : (
				<Section title="Resources">
					<Text tone="muted">Resources are defined by the game&apos;s default profile. This profile changes their settings in the Config tab.</Text>
				</Section>
			)}
			{linked ? (
				<Section title="Profile document">
					<CodeBlock code={JSON.stringify(doc, null, 2)} label="profile document" />
				</Section>
			) : (
				<DocumentEditor document={doc} onApply={setDoc} />
			)}
		</Stack>
	);

	const errors = new Map((problem?.locations ?? []).map((entry) => [entry.location, entry.text]));

	// An overlay without a method inherits method, command and signal from the game
	const inherited = inheritedQuery.data?.resolved.stop ?? resolved?.stop ?? {};
	const ownMethod = overlay.stop?.method !== undefined;
	const sharedStop = { ...inherited, ...(ownMethod ? { command: undefined, signal: undefined, ...overlay.stop } : {}) };

	const startup = isDefault ? (
		<Stack gap="lg">
			<StartupEditor readOnly={linked} steps={definition.launch} onChange={(launch) => setDoc({ ...definition, launch })} />
			<StopSettings
				readOnly={linked}
				stop={definition.stop ?? {}}
				timeout={definition.stop?.graceful_timeout_secs}
				errors={errors}
				onMethodChange={(changes) => setDoc({ ...definition, stop: DefinitionEdit.changeStop(definition.stop ?? {}, changes) })}
				onTimeoutChange={(seconds) =>
					setDoc({ ...definition, stop: DefinitionEdit.changeStop(definition.stop ?? {}, { graceful_timeout_secs: seconds }) })
				}
			/>
			<InstallSettings
				readOnly={linked}
				definition={definition}
				steam={gameQuery.data?.source_kind === "steam"}
				errors={errors}
				onChange={(field, os, text) => setDoc(DefinitionEdit.setPerSystem(definition, field, os, text))}
			/>
		</Stack>
	) : previewQuery.isPending || inheritedQuery.isPending ? (
		<Card>
			<Skeleton shape="block" />
		</Card>
	) : resolved ? (
		<Stack gap="lg">
			<StartupOptions
				steps={resolved.launch}
				overlay={overlay}
				onToggle={(step, option, enabled) => setDoc(DefinitionEdit.setOverlayOption(overlay as Overlay, step, option, enabled))}
			/>
			<StopSettings
				stop={sharedStop}
				timeout={overlay.stop?.graceful_timeout_secs}
				errors={errors}
				overridden={overlay.stop !== undefined}
				methodLocked={mayChangeStop ? undefined : "Changing the stop method, command or signal needs the settings.manage permission"}
				onMethodChange={(changes) => setDoc(DefinitionEdit.setOverlayStop(overlay, inherited, changes))}
				onTimeoutChange={(seconds) => setDoc(DefinitionEdit.setOverlayStopTimeout(overlay, seconds))}
				onReset={ownMethod ? () => setDoc(DefinitionEdit.resetOverlayStopMethod(overlay)) : undefined}
			/>
		</Stack>
	) : (
		<ErrorState message={describeError(previewQuery.error).message} onRetry={() => void previewQuery.refetch()} />
	);

	const transfer = (
		<Stack gap="lg">
			<Section title="Export, import and clone">
				<Stack direction="row" gap="sm">
					<Button
						intent="neutral"
						onClick={async () => {
							const exported = await profilesApi.exportProfile(profile.id);
							downloadJson(exported.filename, exported.document);
						}}
					>
						Export profile
					</Button>
					<ImportExportDialog subject="profile" trigger={<Button intent="neutral">Import a profile</Button>} />
					<Button intent="neutral" pending={clone.isPending} onClick={() => clone.mutate()}>
						Clone profile
					</Button>
				</Stack>
			</Section>
			{!isDefault ? (
				<Section title="Danger zone" tone="error">
					<Text tone="muted">Servers that use this profile must be moved to another one first.</Text>
					<Stack direction="row" gap="sm">
						<ConfirmDestructive
							targetName={profile.name}
							verb="Delete"
							requireTyping
							consequences="Servers that use this profile must be moved to another one first."
							onConfirm={() => remove.mutateAsync()}
							trigger={<Button intent="error">Delete profile</Button>}
						/>
					</Stack>
				</Section>
			) : null}
		</Stack>
	);

	return (
		<PageLayout>
			<ProfileHeader
				title={profile.name}
				meta={
					<>
						<Badge tone={isDefault ? "primary" : "info"}>
							{isDefault ? "Default profile" : profile.kind === "shared" ? "Shared profile" : "Server profile"}
						</Badge>
						{profile.review_required ? <Badge tone="warning">Needs review</Badge> : null}
						{linked ? <Badge tone="info">{managedBy === "upstream" ? "From the upstream catalog" : "From the catalog"}</Badge> : null}
					</>
				}
				description={
					gameQuery.data ? (
						<p>
							Game:{" "}
							<Link to="/games/$gameId" params={{ gameId: gameQuery.data.id }}>
								{gameQuery.data.name}
							</Link>{" "}
							<SystemList game={gameQuery.data} compact />
						</p>
					) : undefined
				}
			>
				{linked ? null : (
					<div className={classes.name}>
						<TextField
							label="Profile name"
							value={editedName ?? profile.name}
							maxLength={128}
							onChange={(event) => setEditedName(event.target.value)}
						/>
					</div>
				)}
			</ProfileHeader>
			{linked && gameQuery.data ? <FromCatalogNotice game={gameQuery.data} onCreated={onCloned} /> : null}
			{profile.review_required && !linked ? (
				<Alert
					tone="warning"
					role="note"
					action={
						<Button intent="neutral" disabled={dirty} pending={save.isPending} onClick={() => save.mutate({ reviewed: true })}>
							Mark as reviewed
						</Button>
					}
				>
					This profile was converted from an original export. Check its settings, then mark it reviewed.
				</Alert>
			) : null}
			{problem ? (
				<Alert
					tone="error"
					action={
						problem.conflict ? (
							<Button
								intent="neutral"
								onClick={() => {
									setEdited(undefined);
									setEditedName(undefined);
									setProblem(null);
									void profileQuery.refetch();
								}}
							>
								Discard my changes and reload
							</Button>
						) : undefined
					}
				>
					{problem.conflict
						? "This profile changed since you opened it. Reload to see the current version; your draft stays until you do."
						: problem.message}
					{problem.requestId ? <div>Request id: {problem.requestId}</div> : null}
				</Alert>
			) : null}
			<ProfileWarnings resolve={resolved?.warnings} overlaps={profile.warnings} />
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
			{isDefault ? <DiscoveryReview gameId={profile.game_id} disabled={dirty} /> : null}
			{linked ? null : (
				<ActionBar sticky status={dirty ? "Unsaved changes" : "All changes saved"}>
					<Button variant="filled" disabled={!dirty} pending={save.isPending} onClick={() => save.mutate({})}>
						Save
					</Button>
					<Button
						intent="neutral"
						disabled={!dirty || save.isPending}
						onClick={() => {
							setEdited(undefined);
							setEditedName(undefined);
							setProblem(null);
						}}
					>
						Discard changes
					</Button>
				</ActionBar>
			)}
		</PageLayout>
	);
}

function ProfileHeader(props: Pick<PageHeaderProps, "title" | "meta" | "description" | "children">) {
	const breadcrumbs = useBreadcrumbs();
	return <PageHeader {...props} breadcrumbs={breadcrumbs} />;
}
