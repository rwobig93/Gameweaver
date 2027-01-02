import { useMutation, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import { CollapsibleSection, PageFilterBar, PageFilterScope, useHiddenChanges, usePageFilter, useSectionState } from "@/components/filter";
import { ActionBar } from "@/components/layout";
import { Alert, AlertDialog, Button, ErrorState, Skeleton, Text, useToast } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import classes from "../Admin.module.css";
import { AdminPage } from "../AdminPage";
import { settingName } from "../labels";
import { adminSettingsApi, type SettingEntry, SettingsRejected } from "./api";
import { BannerEditor } from "./BannerEditor";
import { GameCatalogSection } from "./GameCatalogSection";
import { buildSections, DANGER_KEYS } from "./groups";
import { SettingField } from "./SettingField";
import { UnsavedChangesGuard } from "./UnsavedChangesGuard";

const BANNER_TITLES: Record<string, string> = { "ui.banner_top": "Top banner", "ui.banner_bottom": "Bottom banner" };

type Draft = Record<string, unknown>;

/** The runtime settings grouped by topic with explicit saves; risky settings sit in their own confirmed section. */
export function SettingsForm() {
	const listing = useQuery({ queryKey: queryKeys.admin.settings(), queryFn: () => adminSettingsApi.list(), retry: false, staleTime: 0 });
	const requestId = listing.error instanceof ApiError ? listing.error.requestId : "";
	return (
		<AdminPage
			title="Settings"
			width="form"
			description={
				<p>
					Email delivery is set up on the <Link to="/admin/email">email page</Link>, and sign-in providers on the{" "}
					<Link to="/admin/auth-providers">providers page</Link>.
				</p>
			}
		>
			{listing.isPending ? (
				<Skeleton shape="block" />
			) : listing.isError ? (
				<ErrorState
					message={listing.error instanceof ApiError ? listing.error.message : "Could not load the settings"}
					{...(requestId ? { requestId } : {})}
					onRetry={() => void listing.refetch()}
				/>
			) : (
				<SettingsFields groups={listing.data} />
			)}
		</AdminPage>
	);
}

function SettingsFields({ groups }: { groups: Parameters<typeof buildSections>[0] }) {
	const { toast } = useToast();
	const { sections, danger, banners, gameCatalog } = useMemo(() => buildSections(groups), [groups]);
	const [draft, setDraft] = useState<Draft>({});
	const [errors, setErrors] = useState<Record<string, string>>({});
	const [failure, setFailure] = useState<string | null>(null);
	const [confirming, setConfirming] = useState(false);
	const filter = usePageFilter();
	const openSections = useSectionState("admin-settings");
	const hiddenChanges = useHiddenChanges(filter);

	const dangerKeys = new Set(DANGER_KEYS);
	const regular = Object.keys(draft).filter((key) => !dangerKeys.has(key));
	const risky = Object.keys(draft).filter((key) => dangerKeys.has(key));

	const change = (key: string, value: unknown): void => {
		setDraft((current) => {
			const next = { ...current };
			if (value === undefined) {
				delete next[key];
			} else {
				next[key] = value;
			}
			return next;
		});
		setErrors((current) => {
			const { [key]: _removed, ...rest } = current;
			return rest;
		});
		setFailure(null);
	};

	const save = useMutation({
		mutationFn: (keys: string[]) => adminSettingsApi.save(Object.fromEntries(keys.map((key) => [key, draft[key]]))),
		// A repeated refusal counts as new, so its section opens and its field takes the focus again
		onMutate: () => {
			setErrors({});
			setFailure(null);
		},
		onSuccess: async (_data, keys) => {
			setDraft((current) => Object.fromEntries(Object.entries(current).filter(([key]) => !keys.includes(key))));
			setErrors({});
			setFailure(null);
			setConfirming(false);
			toast({ title: "Settings saved", tone: "success" });
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.settings() });
			await queryClient.invalidateQueries({ queryKey: queryKeys.session.all() });
		},
		onError: (error) => {
			setConfirming(false);
			setErrors(error instanceof SettingsRejected ? { ...error.errors } : {});
			setFailure(error instanceof ApiError ? error.message : "Could not reach the server. Try again.");
		},
	});

	const field = (entry: SettingEntry) => <SettingField key={entry.key} entry={entry} draft={draft[entry.key]} error={errors[entry.key]} onChange={change} />;
	const ssoOnTurningOn = draft["auth.sso_only"] === true;

	return (
		<PageFilterScope filter={filter} sections={openSections}>
			<PageFilterBar filter={filter} sections={openSections} />
			<UnsavedChangesGuard dirty={Object.keys(draft).length > 0} />
			{failure ? <Alert tone="error">{failure}</Alert> : null}

			{sections.map((section) => (
				<CollapsibleSection key={section.id} id={`settings-${section.id}`} title={section.title} flush>
					{section.entries.map(field)}
				</CollapsibleSection>
			))}

			{gameCatalog.length > 0 ? <GameCatalogSection entries={gameCatalog} draft={draft} field={field} onChange={change} /> : null}

			{banners.length > 0 ? (
				<CollapsibleSection id="settings-banners" title="Banners" flush>
					{banners.map((entry) => (
						<BannerEditor
							key={entry.key}
							entry={entry}
							title={BANNER_TITLES[entry.key] ?? entry.key}
							draft={draft[entry.key]}
							error={errors[entry.key]}
							onChange={change}
						/>
					))}
				</CollapsibleSection>
			) : null}

			<ActionBar sticky status={Object.keys(draft).length > 0 ? `Unsaved changes${hiddenChanges > 0 ? `, ${hiddenChanges} hidden` : ""}` : undefined}>
				<Button variant="filled" disabled={regular.length === 0} pending={save.isPending && !confirming} onClick={() => save.mutate(regular)}>
					Save changes
				</Button>
				<Button
					intent="neutral"
					disabled={regular.length === 0 && risky.length === 0}
					onClick={() => {
						setDraft({});
						setErrors({});
						setFailure(null);
					}}
				>
					Discard changes
				</Button>
			</ActionBar>

			{danger.length > 0 ? (
				<CollapsibleSection
					id="settings-danger"
					title="Danger zone"
					tone="error"
					flush
					pinWhileChanged
					footer={
						<Button intent="error" disabled={risky.length === 0} onClick={() => setConfirming(true)}>
							Apply danger zone changes
						</Button>
					}
				>
					<div className={classes.block}>
						<Text tone="muted" size="sm">
							These settings change who can sign in or which networks the server may reach. Each change asks for confirmation.
						</Text>
					</div>
					{danger.map(field)}
				</CollapsibleSection>
			) : null}

			<AlertDialog
				open={confirming}
				onOpenChange={setConfirming}
				title="Apply these changes?"
				description="These settings affect every account and every network connection the server makes."
				actionLabel="Apply changes"
				actionIntent="error"
				actionPending={save.isPending}
				onAction={() => save.mutate(risky)}
			>
				<ul>
					{risky.map((key) => (
						<li key={key}>
							{settingName(key)} <code>{key}</code>
						</li>
					))}
				</ul>
				{ssoOnTurningOn ? (
					<Alert tone="warning" role="alert">
						Turning on SSO-only hides the local sign-in form. If the providers stop working, nobody can sign in with a password. Admins can still
						sign in locally at <code>/login?local=1</code>.
					</Alert>
				) : null}
			</AlertDialog>
		</PageFilterScope>
	);
}
