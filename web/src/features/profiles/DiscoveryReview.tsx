import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Section, Stack } from "@/components/layout";
import {
	Alert,
	Badge,
	Button,
	Card,
	CheckboxGroup,
	Dialog,
	DialogClose,
	FormRow,
	RadioGroup,
	Select,
	Skeleton,
	Switch,
	Text,
	TextField,
	useToast,
} from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { ArgumentListEditor, cleanArguments } from "./ArgumentListEditor";
import classes from "./DiscoveryReview.module.css";
import {
	type ConfigPick,
	type ConfigSuggestion,
	type DiscoveryDiff,
	type DiscoveryReport,
	discoveryApi,
	type ExecutableSuggestion,
	type LaunchPick,
	type Picks,
} from "./discoveryApi";

const CONTENT_OPTIONS = ["raw", "ini", "json", "xml"].map((value) => ({ value, label: value }));

export interface DiscoveryReviewProps {
	gameId: string;
	/** Accepting changes the stored default profile, so it is off while the page holds unsaved edits. */
	disabled?: boolean;
}

interface ReportReviewProps {
	gameId: string;
	report: DiscoveryReport;
	profileVersion: number | null;
	canPickLaunch: boolean;
	disabled: boolean;
	onChanged: () => void;
}

function describeConfig(config: ConfigSuggestion): string {
	return `${config.path} (${config.format}, ${config.size_bytes} bytes)`;
}

/** One pending report: pick suggestions, edit them, preview the additions, then accept or dismiss. */
function ReportReview({ gameId, report, profileVersion, canPickLaunch, disabled, onChanged }: ReportReviewProps) {
	const { toast } = useToast();
	const [launch, setLaunch] = useState<LaunchPick | null>(null);
	const [configs, setConfigs] = useState<Record<string, ConfigPick>>({});
	const [diff, setDiff] = useState<DiscoveryDiff | null>(null);

	const picks = (): Picks => ({
		launch: launch ? { path: launch.path, key: launch.key.trim(), args: cleanArguments(launch.args) } : null,
		configs: Object.values(configs).map((pick) => ({ ...pick, key: pick.key.trim() })),
	});
	// The default profile of a game that follows a catalog is read only, so the server's own profile takes the picks.
	const target = diff?.profile_kind === "server" ? "the server's own profile" : "the default profile";
	const nothingPicked = launch === null && Object.keys(configs).length === 0;

	const fail = (title: string) => (error: unknown) => {
		const described = describeError(error);
		const stale = error instanceof ApiError && error.code === "version_conflict";
		toast({
			title,
			description: stale ? "The profile changed since this page loaded; reload and review again." : described.message,
			tone: "error",
			...(described.requestId ? { copyText: described.requestId } : {}),
		});
		if (stale) {
			onChanged();
		}
	};

	const preview = useMutation({
		mutationFn: () => discoveryApi.preview(gameId, report.id, picks()),
		onSuccess: setDiff,
		onError: fail("These choices cannot be added"),
	});
	const accept = useMutation({
		mutationFn: () => discoveryApi.accept(gameId, report.id, picks(), diff?.profile_version ?? 0),
		onSuccess: () => {
			setDiff(null);
			toast({ title: `Added to ${target}`, tone: "success" });
			onChanged();
		},
		onError: fail("Could not add the suggestions"),
	});
	const dismiss = useMutation({
		mutationFn: () => discoveryApi.dismiss(gameId, report.id),
		onSuccess: onChanged,
		onError: fail("Could not dismiss the report"),
	});

	const toggleConfig = (config: ConfigSuggestion, on: boolean) =>
		setConfigs((current) => {
			const next = { ...current };
			if (on) {
				next[config.path] = { path: config.path, key: config.suggested_key, content: config.content };
			} else {
				delete next[config.path];
			}
			return next;
		});

	return (
		<Section level={3} title={`Scan of ${report.host_os} server`}>
			<Text tone="muted">
				Scan on {report.host_os} at {formatDateTime(report.created_at)}: {report.file_count} candidate files
				{report.truncated ? " (the list was cut short)" : ""}.
			</Text>

			{canPickLaunch ? (
				<Stack>
					{report.executables.length === 0 ? (
						<Text tone="muted">No executable looks like a game server.</Text>
					) : (
						<RadioGroup
							label="Start-up executable"
							variant="cards"
							value={launch?.path ?? ""}
							onChange={(path) => {
								const executable = report.executables.find((entry) => entry.path === path);
								if (executable) {
									setLaunch({ path: executable.path, key: executable.suggested_key, args: [] });
								}
							}}
							options={report.executables.map((executable: ExecutableSuggestion) => ({
								value: executable.path,
								label: <span className={classes.path}>{executable.path}</span>,
								meta: <Badge tone={executable.confidence >= 70 ? "success" : "info"}>{executable.confidence}% likely</Badge>,
								hint: executable.reasons.join(", ") || undefined,
							}))}
						/>
					)}
					{launch ? (
						<div className={classes.detail}>
							<TextField
								label="Step key"
								value={launch.key}
								maxLength={64}
								onChange={(event) => setLaunch({ ...launch, key: event.target.value })}
							/>
							<ArgumentListEditor
								label="Arguments"
								hint="Each field is one argument and may contain spaces. Placeholders such as {{gw.game_port}} are allowed."
								args={launch.args}
								onChange={(args) => setLaunch({ ...launch, args })}
							/>
							<div>
								<Button intent="neutral" onClick={() => setLaunch(null)}>
									Clear the executable choice
								</Button>
							</div>
						</div>
					) : null}
				</Stack>
			) : (
				<Text tone="muted">The default profile already has a start-up step for {report.host_os}.</Text>
			)}

			<CheckboxGroup label="Configuration files">
				<ul className={classes.choices}>
					{report.configs.length === 0 ? (
						<li>
							<Text tone="muted">No configuration files were found.</Text>
						</li>
					) : null}
					{report.configs.map((config: ConfigSuggestion) => {
						const pick = configs[config.path];
						return (
							<li key={config.path}>
								<div className={classes.choice}>
									<Switch label={describeConfig(config)} checked={pick !== undefined} onCheckedChange={(on) => toggleConfig(config, on)} />
									<Badge tone={config.confidence >= 70 ? "success" : "info"}>{config.confidence}% likely</Badge>
								</div>
								{pick ? (
									<div className={classes.detail}>
										<TextField
											label={`Resource key for ${config.path}`}
											value={pick.key}
											maxLength={64}
											onChange={(event) => setConfigs({ ...configs, [config.path]: { ...pick, key: event.target.value } })}
										/>
										<Select
											label={`Content type for ${config.path}`}
											showLabel
											options={CONTENT_OPTIONS}
											value={pick.content}
											onValueChange={(content) => setConfigs({ ...configs, [config.path]: { ...pick, content } })}
										/>
									</div>
								) : null}
							</li>
						);
					})}
				</ul>
			</CheckboxGroup>

			<Stack direction="row" gap="sm">
				<Button disabled={nothingPicked || disabled || profileVersion === null} pending={preview.isPending} onClick={() => preview.mutate()}>
					Review changes
				</Button>
				<Button intent="neutral" pending={dismiss.isPending} onClick={() => dismiss.mutate()}>
					Dismiss
				</Button>
				{disabled ? (
					<Text as="span" tone="muted">
						Save or discard your edits first.
					</Text>
				) : null}
			</Stack>

			<Dialog
				open={diff !== null}
				onOpenChange={(open) => {
					if (!open) {
						setDiff(null);
					}
				}}
				title={`Add to ${target}`}
				description="Nothing is changed until you confirm. These additions are the only changes."
				footer={
					<>
						<DialogClose asChild>
							<Button intent="neutral">Cancel</Button>
						</DialogClose>
						<Button variant="filled" pending={accept.isPending} onClick={() => accept.mutate()}>
							{diff?.profile_kind === "server" ? "Add to the server's profile" : "Add to default profile"}
						</Button>
					</>
				}
			>
				{diff ? (
					<ul className={classes.diff}>
						{diff.launch ? (
							<li>
								Start-up step <strong>{diff.launch.key}</strong> for {diff.launch.os}:{" "}
								<span className={classes.path}>{diff.launch.executable}</span>
								{diff.launch.interpreter ? ` (run with ${diff.launch.interpreter})` : ""}
								{diff.launch.args.length ? ` with arguments ${diff.launch.args.join(" ")}` : ""}
							</li>
						) : null}
						{diff.resources.map((resource) => (
							<li key={resource.key}>
								Config file <strong>{resource.key}</strong>: <span className={classes.path}>{resource.path}</span> as {resource.content}
							</li>
						))}
					</ul>
				) : null}
			</Dialog>
		</Section>
	);
}

/**
 * Suggestions from a scan of an installed server: a start-up executable and configuration files for the game's default
 * profile. Nothing is added until a person picks, reviews and confirms it.
 */
export function DiscoveryReview({ gameId, disabled = false }: DiscoveryReviewProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [server, setServer] = useState<string | null>(null);
	const [scanning, setScanning] = useState(false);

	const overview = useQuery({
		queryKey: queryKeys.catalog.discovery(gameId),
		queryFn: () => discoveryApi.overview(gameId),
		refetchInterval: scanning ? 3000 : false,
	});
	const servers = useQuery({
		queryKey: [...queryKeys.catalog.discovery(gameId), "servers"],
		queryFn: () => discoveryApi.servers(gameId),
		enabled: overview.isSuccess,
	});

	const pending = (overview.data?.reports ?? []).filter((report) => report.state === "pending");
	if (scanning && pending.length > 0) {
		setScanning(false);
	}

	const refresh = () => {
		void client.invalidateQueries({ queryKey: queryKeys.catalog.discovery(gameId) });
		void client.invalidateQueries({ queryKey: queryKeys.catalog.profiles() });
		const profileId = overview.data?.default_profile_id;
		if (profileId) {
			void client.invalidateQueries({ queryKey: queryKeys.catalog.profile(profileId) });
		}
	};

	const scan = useMutation({
		mutationFn: (serverId: string) => discoveryApi.scan(gameId, serverId),
		onSuccess: () => {
			setScanning(true);
			toast({ title: "Scan started", description: "The suggestions appear here when the host has finished.", tone: "info" });
		},
		onError: (error) => toast({ title: "Could not start the scan", description: describeError(error).message, tone: "error" }),
	});

	if (overview.isPending) {
		return (
			<Card>
				<Skeleton shape="block" />
			</Card>
		);
	}
	if (overview.isError) {
		// Reading the profile does not need the permission to change the catalog.
		return overview.error instanceof ApiError && overview.error.status === 403 ? null : <Alert tone="error">{describeError(overview.error).message}</Alert>;
	}
	const data = overview.data;
	const missing = data.launch_missing_for;
	const serverOptions = (servers.data ?? []).map((item) => ({ value: item.id, label: item.name }));

	return (
		<Section title="Install discovery">
			{missing.length > 0 ? (
				<Alert tone="info" role="note">
					This game has no start-up step for {missing.join(" and ")} yet, so servers there need setup before they can start. After an install, the
					host scans the server directory and suggests what to add here.
				</Alert>
			) : null}
			{serverOptions.length > 0 ? (
				<FormRow
					actions={
						<Button intent="neutral" disabled={server === null} pending={scan.isPending || scanning} onClick={() => server && scan.mutate(server)}>
							Scan for suggestions
						</Button>
					}
				>
					<Select
						label="Server to scan"
						showLabel
						options={serverOptions}
						{...(server ? { value: server } : {})}
						onValueChange={setServer}
						placeholder="Choose a server"
					/>
				</FormRow>
			) : null}
			{pending.length === 0 && !scanning ? <Text tone="muted">No suggestions waiting for review.</Text> : null}
			{scanning && pending.length === 0 ? <Text role="status">Waiting for the host to finish the scan...</Text> : null}
			{pending.map((report) => (
				<ReportReview
					key={report.id}
					gameId={gameId}
					report={report}
					profileVersion={data.default_profile_version}
					canPickLaunch={missing.includes(report.host_os)}
					disabled={disabled}
					onChanged={refresh}
				/>
			))}
		</Section>
	);
}
