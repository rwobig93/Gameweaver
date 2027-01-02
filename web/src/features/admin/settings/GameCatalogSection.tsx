import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { type KeyValueItem, KeyValueList } from "@/components/data";
import { CollapsibleSection, FilterItem, type FilterText } from "@/components/filter";
import { Stack } from "@/components/layout";
import { Alert, AlertDialog, Badge, type BadgeTone, Button, ErrorState, Skeleton, Text, useToast } from "@/components/ui";
import { AddAllGames } from "@/features/games/AddAllGames";
import { CATALOG_JOB, type CatalogStatus, catalogApi } from "@/features/games/catalogApi";
import { useCatalogEntries } from "@/features/games/Untested";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import classes from "../Admin.module.css";
import { jobsApi } from "../jobs/api";
import type { SettingEntry } from "./api";

/** How often and how long the state is read again after a sync was started. */
const SYNC_POLL_MS = 2000;
const SYNC_WAIT_MS = 120_000;

const STATES: Record<CatalogStatus["status"], { label: string; tone: BadgeTone; text: string }> = {
	never: { label: "Not checked yet", tone: "neutral", text: "The catalog was not checked yet. It is checked once a day" },
	current: { label: "Up to date", tone: "success", text: "The newest catalog is in use" },
	behind: { label: "Older copy at the source", tone: "info", text: "The source has an older catalog than this server, which keeps its own" },
	not_published: {
		label: "Nothing published yet",
		tone: "neutral",
		text: "No catalog has been published yet. Games use the definitions that came with this Gameweaver",
	},
	needs_newer_server: { label: "Needs a newer Gameweaver", tone: "warning", text: "Update Gameweaver to get the newest catalog. The last copy stays in use" },
	failed: { label: "Failed", tone: "error", text: "No source gave a usable catalog. The last copy stays in use" },
	off: { label: "Off", tone: "neutral", text: "Catalog updates are off. Games keep the definitions they have" },
	not_configured: { label: "Not set up", tone: "warning", text: "Set the address of your catalog below" },
	confirmation_needed: { label: "Waiting for confirmation", tone: "warning", text: "Confirm below that the catalog may be used without a signature" },
};

const SITES: Record<string, string> = { github: "GitHub", gitlab: "GitLab", custom: "Your own catalog" };

/** The states whose server message says something the fixed text does not. */
const WITH_REASON: readonly CatalogStatus["status"][] = ["failed", "needs_newer_server"];

function time(value: string | null): string {
	return value ? formatDateTime(value) : "Never";
}

function statusTerms(status: CatalogStatus): FilterText {
	const state = STATES[status.status];
	return [
		state.label,
		state.text,
		status.message,
		"Last checked",
		"Last successful check",
		"Source in use",
		"Published",
		"Commit",
		"Games",
		"Sync now",
		"Add all",
		status.commit,
		SITES[status.used_site ?? ""],
		status.sites.map((site) => site.error),
		status.skipped.map((item) => [item.entry, item.reason]),
	];
}

function StatusFacts({ status }: { status: CatalogStatus }) {
	const state = STATES[status.status];
	const facts: KeyValueItem[] = [
		{ label: "Last checked", value: time(status.last_run_at) },
		{ label: "Last successful check", value: time(status.last_success_at) },
		{ label: "Source in use", value: status.built_in ? "Built into this Gameweaver" : (SITES[status.used_site ?? ""] ?? "Unknown") },
		{ label: "Published", value: status.created_at ? formatDateTime(status.created_at) : "" },
		{ label: "Commit", value: status.commit ? <code>{status.commit.slice(0, 12)}</code> : "" },
		{ label: "Games", value: String(status.games) },
	];
	// An address without a catalog answers with an error, which is expected until the first publish
	const errors = status.status === "not_published" ? [] : status.sites.filter((site) => site.error !== "");
	return (
		<Stack>
			<Stack direction="row" gap="sm">
				<Badge tone={state.tone}>{state.label}</Badge>
				<Text>{state.text}</Text>
			</Stack>
			{WITH_REASON.includes(status.status) && status.message ? (
				<Alert tone={status.status === "failed" ? "error" : "warning"} role="note">
					{status.message}
				</Alert>
			) : null}
			<KeyValueList items={facts.filter((item) => item.value !== "")} />
			{errors.length > 0 ? (
				<ul aria-label="Source errors">
					{errors.map((site) => (
						<li key={site.site}>
							{SITES[site.site]}: {site.error}
						</li>
					))}
				</ul>
			) : null}
			{status.skipped.length > 0 ? (
				<Alert tone="warning" role="note">
					Games of the catalog this server does not use:
					<ul aria-label="Skipped games">
						{status.skipped.map((item) => (
							<li key={item.entry}>
								{item.entry}: {item.reason}
							</li>
						))}
					</ul>
				</Alert>
			) : null}
		</Stack>
	);
}

/** Where the catalog comes from and how the last check went, with a sync for those who may run jobs. */
function CatalogState({ unsaved }: { unsaved: boolean }) {
	const can = useCan();
	const { toast } = useToast();
	const client = useQueryClient();
	const catalog = useCatalogEntries();
	const [waiting, setWaiting] = useState<{ lastRun: string | null; until: number } | null>(null);
	const query = useQuery({
		queryKey: queryKeys.catalog.status(),
		queryFn: () => catalogApi.status(),
		retry: false,
		staleTime: 0,
		refetchInterval: (state) => (waiting && state.state.data?.last_run_at === waiting.lastRun && Date.now() < waiting.until ? SYNC_POLL_MS : false),
	});
	const sync = useMutation({
		mutationFn: () => jobsApi.run(CATALOG_JOB),
		onSuccess: () => {
			setWaiting({ lastRun: query.data?.last_run_at ?? null, until: Date.now() + SYNC_WAIT_MS });
			toast({ title: "Catalog sync started", tone: "info" });
			void client.invalidateQueries({ queryKey: queryKeys.catalog.all() });
		},
		onError: (error) => toast({ title: "Could not start the catalog sync", description: describeError(error).message, tone: "error" }),
	});

	if (query.isPending) {
		return (
			<div className={classes.block}>
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError) {
		return (
			<div className={classes.block}>
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
			</div>
		);
	}
	return (
		<FilterItem className={classes.block} terms={statusTerms(query.data)}>
			<StatusFacts status={query.data} />
			{can("jobs.manage") || can("game.manage") ? (
				<Stack direction="row" gap="sm">
					{can("jobs.manage") ? (
						<Button intent="neutral" disabled={unsaved} pending={sync.isPending} onClick={() => sync.mutate()}>
							Sync now
						</Button>
					) : null}
					<AddAllGames entries={catalog ?? []} />
					{can("jobs.manage") && unsaved ? (
						<Text as="span" tone="muted">
							Save your changes first.
						</Text>
					) : null}
				</Stack>
			) : null}
		</FilterItem>
	);
}

interface UnsignedConfirmationProps {
	url: string;
	confirmed: boolean;
	readOnly: boolean;
	onChange: (value: string) => void;
}

/** A custom catalog without a key is used only after its address is confirmed. */
function UnsignedConfirmation({ url, confirmed, readOnly, onChange }: UnsignedConfirmationProps) {
	const [asking, setAsking] = useState(false);
	return (
		<Alert
			tone="warning"
			role="note"
			action={
				readOnly ? undefined : confirmed ? (
					<Button intent="neutral" onClick={() => onChange("")}>
						Withdraw confirmation
					</Button>
				) : (
					<Button intent="warning" onClick={() => setAsking(true)}>
						Use without a signature
					</Button>
				)
			}
		>
			{confirmed
				? "This catalog is used without a signature. Whoever controls its address decides what your hosts run."
				: "Without a public key this catalog is not used until you confirm that it may be used without a signature."}
			<AlertDialog
				open={asking}
				onOpenChange={setAsking}
				title="Use this catalog without a signature?"
				description={`Whoever controls ${url} decides which programs your hosts run. Nothing checks that the files were not changed on the way from its author.`}
				actionLabel="Confirm"
				actionIntent="error"
				onAction={() => {
					setAsking(false);
					onChange(url);
				}}
			/>
		</Alert>
	);
}

export interface GameCatalogSectionProps {
	entries: readonly SettingEntry[];
	draft: Readonly<Record<string, unknown>>;
	field: (entry: SettingEntry) => ReactNode;
	onChange: (key: string, value: unknown) => void;
}

/** The catalog settings with the state of the catalog; the custom source's fields show only when it is chosen. */
export function GameCatalogSection({ entries, draft, field, onChange }: GameCatalogSectionProps) {
	const effective = (key: string): string => {
		const entry = entries.find((item) => item.key === key);
		const edited = draft[key];
		const value = edited === undefined ? entry?.value : edited === null ? entry?.default : edited;
		return typeof value === "string" ? value : "";
	};
	const custom = effective("catalog.source") === "custom";
	const url = effective("catalog.custom_url");
	const unsigned = entries.find((entry) => entry.key === "catalog.custom_unsigned_url");
	const shown = entries.filter((entry) => entry.key !== "catalog.custom_unsigned_url" && (custom || !entry.key.startsWith("catalog.custom_")));

	return (
		<CollapsibleSection id="settings-game-catalog" title="Game catalog" flush>
			<CatalogState unsaved={entries.some((entry) => draft[entry.key] !== undefined)} />
			{shown.map(field)}
			{custom && unsigned && url !== "" && effective("catalog.custom_minisign_pubkey") === "" ? (
				<FilterItem
					className={classes.block}
					terms={[unsigned.key, unsigned.description, url, "signature"]}
					changed={draft[unsigned.key] !== undefined}
				>
					<UnsignedConfirmation
						url={url}
						confirmed={effective("catalog.custom_unsigned_url") === url}
						readOnly={unsigned.read_only}
						onChange={(value) => onChange(unsigned.key, value)}
					/>
				</FilterItem>
			) : null}
		</CollapsibleSection>
	);
}
