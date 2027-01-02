import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useId, useState } from "react";
import { SimpleTable } from "@/components/data";
import { CollapsibleSection, FilterItem } from "@/components/filter";
import { Section } from "@/components/layout";
import { Alert, Badge, Button, Checkbox, CodeBlock, ConfirmDestructive, ErrorState, FormRow, Skeleton, Text, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { PermissionChecklist } from "../roles/PermissionChecklist";
import { type CreatedToken, usersApi } from "./api";

/** The token text, its warnings and an acknowledgment that must be ticked before the text goes away. */
export function TokenSecret({ created, onDone }: { created: CreatedToken; onDone: () => void }) {
	const [acknowledged, setAcknowledged] = useState(false);
	return (
		<Section
			title="Copy the token now"
			level={3}
			tone="primary"
			footer={
				<Button variant="filled" disabled={!acknowledged} onClick={onDone}>
					Done
				</Button>
			}
		>
			<Text>It is shown only once and cannot be read again.</Text>
			<div data-testid="token-value">
				<CodeBlock code={created.value} label="token" />
			</div>
			{created.warnings.map((warning) => (
				<Alert key={warning.code} tone="warning" role="alert">
					{warning.message}
				</Alert>
			))}
			<Checkbox label="I have copied the token and stored it safely" checked={acknowledged} onCheckedChange={setAcknowledged} />
		</Section>
	);
}

/** Tokens of one service account: list, issue and revoke. */
export function ServiceAccountTokens({ accountId }: { accountId: string }) {
	const queryClient = useQueryClient();
	const query = useQuery({ queryKey: queryKeys.admin.serviceTokens(accountId), queryFn: () => usersApi.tokens(accountId), retry: false });
	const [name, setName] = useState("");
	const [days, setDays] = useState("90");
	const [scopes, setScopes] = useState<string[]>([]);
	const [created, setCreated] = useState<CreatedToken | null>(null);
	const formId = useId();
	const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.admin.serviceTokens(accountId) });
	const mint = useMutation({
		mutationFn: () => usersApi.mintToken(accountId, { name: name.trim(), scopes, expires_in_days: Number(days) }),
		onSuccess: async (token) => {
			setCreated(token);
			setName("");
			setScopes([]);
			await refresh();
		},
	});
	const revoke = useMutation({ mutationFn: (id: string) => usersApi.revokeToken(accountId, id), onSuccess: refresh });
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		mint.mutate();
	};

	return (
		<>
			{created ? <TokenSecret created={created} onDone={() => setCreated(null)} /> : null}
			<CollapsibleSection id="user-tokens" title="API tokens" flush searchContent error={revoke.isError}>
				<div className={classes.block}>
					<Text tone="muted" size="sm">
						Prefer a few scopes over many. A token cannot carry a permission the account does not hold, and a token covering every permission acts
						as a full administrator.
					</Text>
				</div>
				{query.isPending ? (
					<Skeleton shape="block" />
				) : query.isError ? (
					<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
				) : (
					<SimpleTable
						caption="Issued tokens"
						columns={[
							{ id: "name", header: "Name", primary: true, cell: (token) => token.name },
							{
								id: "status",
								header: "Status",
								cell: (token) => (
									<>
										<Badge tone={token.status === "active" ? "success" : "neutral"}>{token.status}</Badge>{" "}
										{token.admin_level ? <Badge tone="warning">Full admin access</Badge> : null}
									</>
								),
							},
							{ id: "expires", header: "Expires", cell: (token) => formatDate(token.expires_at) },
							{
								id: "actions",
								header: "Actions",
								hideHeader: true,
								align: "end",
								cell: (token) =>
									token.status === "active" ? (
										<ConfirmDestructive
											targetName={token.name}
											verb="Revoke"
											consequences="Anything using this token stops working."
											onConfirm={() => revoke.mutateAsync(token.id)}
											trigger={<Button intent="error">Revoke</Button>}
										/>
									) : null,
							},
						]}
						rows={query.data ?? []}
						rowKey={(token) => token.id}
						empty={
							<div className={classes.block}>
								<Text tone="muted">No tokens have been issued.</Text>
							</div>
						}
					/>
				)}
				{revoke.error ? (
					<div className={classes.block}>
						<ActionError error={revoke.error} />
					</div>
				) : null}
			</CollapsibleSection>
			<CollapsibleSection
				id="user-token-issue"
				title="Issue a token"
				error={mint.isError}
				footer={
					<Button type="submit" form={formId} variant="filled" pending={mint.isPending} disabled={name.trim() === "" || scopes.length === 0}>
						Issue token
					</Button>
				}
			>
				<form id={formId} onSubmit={submit} className={classes.form} aria-label="Issue a token">
					<FilterItem terms={["Token name", name, "Lifetime in days", days]}>
						<FormRow>
							<TextField label="Token name" required maxLength={64} value={name} onChange={(event) => setName(event.target.value)} />
							<TextField
								label="Lifetime in days"
								type="number"
								min={1}
								max={365}
								value={days}
								onChange={(event) => setDays(event.target.value)}
							/>
						</FormRow>
					</FilterItem>
					<PermissionChecklist label="Token scopes" selected={scopes} onChange={setScopes} />
					<ActionError error={mint.error} />
				</form>
			</CollapsibleSection>
		</>
	);
}
