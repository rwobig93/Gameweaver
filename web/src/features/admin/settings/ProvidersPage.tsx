import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { CardGrid, EntityCard } from "@/components/data";
import { FilterItem, PageFilterBar, PageFilterScope, usePageFilter } from "@/components/filter";
import { Alert, Badge, Button, ConfirmDestructive, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { formatDateTime } from "@/lib/format/dateTime";
import { AdminPage } from "../AdminPage";
import { adminSettingsApi, type ProviderView } from "./api";
import { ProviderEditor } from "./ProviderEditor";
import { ProviderTest } from "./ProviderTest";

type Editing = { kind: "new" } | { kind: "edit"; id: string } | null;

/** Lists the sign-in providers and opens the editor for a new or existing one. */
export function ProvidersPage() {
	const providers = useQuery({ queryKey: queryKeys.admin.providers(), queryFn: () => adminSettingsApi.providers(), retry: false, staleTime: 0 });
	const [editing, setEditing] = useState<Editing>(null);
	const remove = useMutation({
		mutationFn: (id: string) => adminSettingsApi.deleteProvider(id),
		onSuccess: () => queryClient.invalidateQueries({ queryKey: queryKeys.admin.providers() }),
	});
	const filter = usePageFilter();
	const current: ProviderView | null = editing?.kind === "edit" ? (providers.data?.find((provider) => provider.id === editing.id) ?? null) : null;

	return (
		<AdminPage
			title="Sign-in providers"
			width="form"
			actions={
				providers.data ? (
					// The editor's own button is the primary one while it is open
					<Button variant={editing ? "outlined" : "filled"} onClick={() => setEditing({ kind: "new" })}>
						Add provider
					</Button>
				) : null
			}
		>
			{providers.isPending ? (
				<Skeleton shape="block" />
			) : providers.isError ? (
				<ErrorState
					message={providers.error instanceof ApiError ? providers.error.message : "Could not load the providers"}
					onRetry={() => void providers.refetch()}
				/>
			) : (
				<PageFilterScope filter={filter}>
					<PageFilterBar filter={filter} />
					{editing ? <ProviderEditor key={editing.kind === "edit" ? editing.id : "new"} provider={current} onDone={() => setEditing(null)} /> : null}
					{remove.isError ? (
						<Alert tone="error">{remove.error instanceof ApiError ? remove.error.message : "Could not delete the provider"}</Alert>
					) : null}
					{providers.data.length === 0 ? (
						<EmptyState
							title="No providers yet"
							description="Add Discord, Google, Spotify or any OpenID Connect provider so people can sign in with it."
						/>
					) : (
						<CardGrid size="list" aria-label="Providers">
							{providers.data.map((provider) => (
								<FilterItem
									key={provider.id}
									terms={[provider.display_name, provider.slug, provider.kind, provider.enabled ? "Enabled" : "Disabled"]}
								>
									<EntityCard
										level={2}
										title={provider.display_name}
										status={
											<span>
												<Badge tone="neutral">{provider.kind}</Badge>{" "}
												<Badge tone={provider.enabled ? "success" : "warning"}>{provider.enabled ? "Enabled" : "Disabled"}</Badge>
											</span>
										}
										subtitle={
											provider.admin_verified_at
												? `An Admin signed in with it on ${formatDateTime(provider.admin_verified_at)}.`
												: "No Admin has signed in with it yet; SSO-only mode needs one."
										}
										actions={
											<>
												<Button intent="neutral" onClick={() => setEditing({ kind: "edit", id: provider.id })}>
													Edit
												</Button>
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
											</>
										}
									/>
								</FilterItem>
							))}
						</CardGrid>
					)}
				</PageFilterScope>
			)}
		</AdminPage>
	);
}
