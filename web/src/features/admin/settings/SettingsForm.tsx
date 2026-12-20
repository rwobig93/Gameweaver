import { useMutation, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import { AlertDialog, Button, ErrorState, SectionHeader, Skeleton, useToast } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { adminSettingsApi, type SettingEntry, SettingsRejected } from "./api";
import { BannerEditor } from "./BannerEditor";
import { buildSections, DANGER_KEYS } from "./groups";
import { SettingField } from "./SettingField";
import classes from "./Settings.module.css";
import { UnsavedChangesGuard } from "./UnsavedChangesGuard";

const BANNER_TITLES: Record<string, string> = { "ui.banner_top": "Top banner", "ui.banner_bottom": "Bottom banner" };

type Draft = Record<string, unknown>;

/** The runtime settings grouped by topic with explicit saves; risky settings sit in their own confirmed section. */
export function SettingsForm() {
	const listing = useQuery({ queryKey: queryKeys.admin.settings(), queryFn: () => adminSettingsApi.list(), retry: false, staleTime: 0 });
	if (listing.isPending) {
		return <Skeleton shape="block" />;
	}
	if (listing.isError) {
		const requestId = listing.error instanceof ApiError ? listing.error.requestId : "";
		return (
			<ErrorState
				message={listing.error instanceof ApiError ? listing.error.message : "Could not load the settings"}
				{...(requestId ? { requestId } : {})}
				onRetry={() => void listing.refetch()}
			/>
		);
	}
	return <SettingsFields groups={listing.data} />;
}

function SettingsFields({ groups }: { groups: Parameters<typeof buildSections>[0] }) {
	const { toast } = useToast();
	const { sections, danger, banners } = useMemo(() => buildSections(groups), [groups]);
	const [draft, setDraft] = useState<Draft>({});
	const [errors, setErrors] = useState<Record<string, string>>({});
	const [failure, setFailure] = useState<string | null>(null);
	const [confirming, setConfirming] = useState(false);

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
		<div className={classes.page}>
			<UnsavedChangesGuard dirty={Object.keys(draft).length > 0} />
			<p className={classes.hint}>
				Email delivery is set up on the <Link to="/admin/email">email page</Link>, and sign-in providers on the{" "}
				<Link to="/admin/auth-providers">providers page</Link>.
			</p>
			{failure ? (
				<p role="alert" className={classes.alert}>
					{failure}
				</p>
			) : null}

			{sections.map((section) => (
				<section key={section.id} aria-labelledby={`settings-${section.id}`} className={classes.section}>
					<h2 id={`settings-${section.id}`} className={classes.sectionTitle}>
						{section.title}
					</h2>
					{section.entries.map(field)}
				</section>
			))}

			{banners.length > 0 ? (
				<section aria-labelledby="settings-banners" className={classes.section}>
					<h2 id="settings-banners" className={classes.sectionTitle}>
						Banners
					</h2>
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
				</section>
			) : null}

			<div className={classes.actions}>
				<Button variant="filled" disabled={regular.length === 0} pending={save.isPending && !confirming} onClick={() => save.mutate(regular)}>
					Save changes
				</Button>
				<Button
					disabled={regular.length === 0 && risky.length === 0}
					onClick={() => {
						setDraft({});
						setErrors({});
						setFailure(null);
					}}
				>
					Discard changes
				</Button>
			</div>

			{danger.length > 0 ? (
				<section aria-label="Danger zone" className={`${classes.section} ${classes.danger}`}>
					<SectionHeader title="Danger zone" level={2} tone="tertiary" />
					<p className={classes.hint}>
						These settings change who can sign in or which networks the server may reach. Each change asks for confirmation.
					</p>
					{danger.map(field)}
					<Button intent="error" variant="filled" disabled={risky.length === 0} onClick={() => setConfirming(true)}>
						Apply danger zone changes
					</Button>
				</section>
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
				<ul className={classes.confirmList}>
					{risky.map((key) => (
						<li key={key}>
							<code>{key}</code>
						</li>
					))}
				</ul>
				{ssoOnTurningOn ? (
					<p className={classes.warning} role="alert">
						Turning on SSO-only hides the local sign-in form. If the providers stop working, nobody can sign in with a password. Admins can still
						sign in locally at <code>/login?local=1</code>.
					</p>
				) : null}
			</AlertDialog>
		</div>
	);
}
