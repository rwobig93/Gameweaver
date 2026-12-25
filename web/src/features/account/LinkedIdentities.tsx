import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Section } from "@/components/layout";
import { Alert, Button, ConfirmDestructive, ErrorState, Skeleton, Text } from "@/components/ui";
import { authApi } from "@/features/auth/api";
import { safeProviderUrl } from "@/features/auth/providerRedirect";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi } from "./api";

const RETURN_TO = "/account/security";

/** Identity providers linked to the account, with link and unlink. The server refuses to remove the last way to sign in. */
export function LinkedIdentities() {
	const queryClient = useQueryClient();
	const identities = useQuery({ queryKey: queryKeys.account.identities(), queryFn: () => accountApi.identities(), retry: false });
	const providers = useQuery({ queryKey: queryKeys.providers.all(), queryFn: () => authApi.providers(), retry: false });
	const unlink = useMutation({
		mutationFn: (id: string) => accountApi.unlinkIdentity(id),
		onSuccess: () => queryClient.invalidateQueries({ queryKey: queryKeys.account.identities() }),
	});
	const link = useMutation({
		mutationFn: async (slug: string) => {
			const target = safeProviderUrl(await accountApi.linkIdentity(slug, RETURN_TO));
			if (!target) {
				throw new Error("The provider sent an address that cannot be used.");
			}
			window.location.assign(target);
		},
	});

	if (identities.isPending) {
		return <Skeleton shape="block" />;
	}
	if (identities.isError) {
		const error = describeError(identities.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void identities.refetch()} />;
	}
	const linked = new Set(identities.data.map((identity) => identity.provider));
	const available = (providers.data?.providers ?? []).filter((provider) => !linked.has(provider.slug));
	const failure = unlink.error ?? link.error;

	return (
		<Section
			title="Linked identities"
			footer={
				available.length > 0
					? available.map((provider) => (
							<Button key={provider.slug} pending={link.isPending && link.variables === provider.slug} onClick={() => link.mutate(provider.slug)}>
								Link {provider.display_name}
							</Button>
						))
					: undefined
			}
		>
			{identities.data.length === 0 ? <Text tone="muted">No identity provider is linked.</Text> : null}
			{identities.data.length > 0 ? (
				<ul className={classes.items}>
					{identities.data.map((identity) => (
						<li key={identity.id} className={classes.entry}>
							<span>
								{identity.provider_name}
								{identity.email_at_link ? ` (${identity.email_at_link})` : ""}
							</span>
							<ConfirmDestructive
								trigger={<Button intent="error">Unlink</Button>}
								targetName={identity.provider_name}
								verb="Unlink"
								consequences={`You can no longer sign in with ${identity.provider_name}. The last way to sign in cannot be removed.`}
								onConfirm={async () => {
									await unlink.mutateAsync(identity.id).catch(() => undefined);
								}}
							/>
						</li>
					))}
				</ul>
			) : null}
			{failure ? <Alert tone="error">{describeError(failure).message}</Alert> : null}
		</Section>
	);
}
