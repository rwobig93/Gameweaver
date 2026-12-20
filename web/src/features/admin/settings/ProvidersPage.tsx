import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, SectionHeader, Skeleton } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { adminSettingsApi, type ProviderView } from "./api";
import { ProviderEditor } from "./ProviderEditor";
import { ProviderTest } from "./ProviderTest";
import classes from "./Settings.module.css";

type Editing = { kind: "new" } | { kind: "edit"; id: string } | null;

/** Lists the sign-in providers and opens the editor for a new or existing one. */
export function ProvidersPage() {
	const providers = useQuery({ queryKey: queryKeys.admin.providers(), queryFn: () => adminSettingsApi.providers(), retry: false, staleTime: 0 });
	const [editing, setEditing] = useState<Editing>(null);
	const remove = useMutation({
		mutationFn: (id: string) => adminSettingsApi.deleteProvider(id),
		onSuccess: () => queryClient.invalidateQueries({ queryKey: queryKeys.admin.providers() }),
	});

	if (providers.isPending) {
		return <Skeleton shape="block" />;
	}
	if (providers.isError) {
		return (
			<ErrorState
				message={providers.error instanceof ApiError ? providers.error.message : "Could not load the providers"}
				onRetry={() => void providers.refetch()}
			/>
		);
	}
	const current: ProviderView | null = editing?.kind === "edit" ? (providers.data.find((provider) => provider.id === editing.id) ?? null) : null;

	return (
		<div className={classes.page}>
			<SectionHeader
				title="Sign-in providers"
				actions={
					<Button variant="filled" onClick={() => setEditing({ kind: "new" })}>
						Add provider
					</Button>
				}
			/>
			{editing ? <ProviderEditor key={editing.kind === "edit" ? editing.id : "new"} provider={current} onDone={() => setEditing(null)} /> : null}
			{remove.isError ? (
				<p role="alert" className={classes.alert}>
					{remove.error instanceof ApiError ? remove.error.message : "Could not delete the provider"}
				</p>
			) : null}
			{providers.data.length === 0 ? (
				<EmptyState title="No providers yet" description="Add Discord, Google, Spotify or any OpenID Connect provider so people can sign in with it." />
			) : (
				<ul className={classes.stack} aria-label="Providers">
					{providers.data.map((provider) => (
						<li key={provider.id} className={classes.section}>
							<div className={classes.row}>
								<strong>{provider.display_name}</strong>
								<span>
									<Badge tone="neutral">{provider.kind}</Badge>{" "}
									<Badge tone={provider.enabled ? "success" : "warning"}>{provider.enabled ? "Enabled" : "Disabled"}</Badge>
								</span>
							</div>
							<p className={classes.hint}>
								{provider.admin_verified_at
									? `An Admin signed in with it on ${provider.admin_verified_at}.`
									: "No Admin has signed in with it yet; SSO-only mode needs one."}
							</p>
							<div className={classes.actions}>
								<Button onClick={() => setEditing({ kind: "edit", id: provider.id })}>Edit</Button>
								<ProviderTest
									provider={provider}
									onVerified={() => void queryClient.invalidateQueries({ queryKey: queryKeys.admin.providers() })}
								/>
								<ConfirmDestructive
									targetName={provider.display_name}
									verb="Delete"
									consequences="People who linked this provider can no longer sign in with it."
									onConfirm={() => remove.mutateAsync(provider.id)}
									trigger={<Button intent="error">Delete</Button>}
								/>
							</div>
						</li>
					))}
				</ul>
			)}
		</div>
	);
}
