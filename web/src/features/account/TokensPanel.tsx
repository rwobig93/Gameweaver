import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { type FormEvent, useState } from "react";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Alert, Badge, Button, CheckboxGroup, CodeBlock, ErrorState, FormRow, Skeleton, Text, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { accountApi, type CreatedToken } from "./api";

function when(iso: string | null): string {
	if (!iso) {
		return "Never";
	}
	return formatDate(iso);
}

/** Create and revoke API tokens. A token's text is shown once, right after it is created. */
export function TokensPanel({ verbs }: { verbs: readonly string[] }) {
	const queryClient = useQueryClient();
	const query = useQuery({ queryKey: queryKeys.account.tokens(), queryFn: () => accountApi.tokens(), retry: false });
	const [name, setName] = useState("");
	const [days, setDays] = useState("90");
	const [scopes, setScopes] = useState<readonly string[]>([]);
	const [created, setCreated] = useState<CreatedToken | null>(null);

	const create = useMutation({
		mutationFn: () => accountApi.createToken({ name: name.trim(), scopes: [...scopes], expires_in_days: Number(days) }),
		onSuccess: async (token) => {
			setCreated(token);
			setName("");
			setScopes([]);
			await queryClient.invalidateQueries({ queryKey: queryKeys.account.tokens() });
		},
	});
	const revoke = useMutation({
		mutationFn: (id: string) => accountApi.revokeToken(id),
		onSuccess: () => queryClient.invalidateQueries({ queryKey: queryKeys.account.tokens() }),
	});

	const submit = (event: FormEvent): void => {
		event.preventDefault();
		setCreated(null);
		create.mutate();
	};

	let list: ReactNode;
	if (query.isPending) {
		list = <Skeleton shape="block" />;
	} else if (query.isError) {
		const error = describeError(query.error);
		list = <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	} else {
		list = (
			<SimpleTable
				caption="API tokens"
				rows={query.data}
				rowKey={(token) => token.id}
				empty={<Text tone="muted">No API tokens.</Text>}
				columns={[
					{
						id: "name",
						header: "Name",
						primary: true,
						cell: (token) => (
							<Stack direction="row" gap="sm">
								<span>{token.name}</span>
								<code>gw_{token.id}</code>
								{token.status === "active" ? null : <Badge tone="neutral">{token.status}</Badge>}
								{token.admin_level ? <Badge tone="warning">Full admin access</Badge> : null}
							</Stack>
						),
					},
					{ id: "expires", header: "Expires", cell: (token) => when(token.expires_at) },
					{ id: "used", header: "Last used", cell: (token) => when(token.last_used_at) },
					{
						id: "actions",
						header: "Actions",
						hideHeader: true,
						align: "end",
						cell: (token) =>
							token.status === "active" ? (
								<Button intent="error" pending={revoke.isPending && revoke.variables === token.id} onClick={() => revoke.mutate(token.id)}>
									Revoke
								</Button>
							) : null,
					},
				]}
			/>
		);
	}

	return (
		<Section title="API tokens">
			{created ? (
				<Alert tone="success">
					<Stack gap="sm">
						<p>
							<strong>{created.token.name}</strong> was created. Copy it now; it is not shown again.
						</p>
						<CodeBlock code={created.value} label="token" />
						{created.warnings.map((warning) => (
							<Text key={warning.code} tone="warning">
								{warning.message}
							</Text>
						))}
					</Stack>
				</Alert>
			) : null}
			{list}
			<form onSubmit={submit}>
				<Section
					title="New token"
					level={3}
					footer={
						<Button type="submit" pending={create.isPending} disabled={name.trim().length === 0 || scopes.length === 0}>
							Create token
						</Button>
					}
				>
					<FormRow>
						<TextField label="Token name" value={name} maxLength={64} required onChange={(event) => setName(event.target.value)} />
						<TextField
							label="Lifetime in days (1 to 365)"
							type="number"
							min={1}
							max={365}
							value={days}
							onChange={(event) => setDays(event.target.value)}
						/>
					</FormRow>
					{verbs.length === 0 ? (
						<Text tone="muted">Your account holds no permissions a token could use.</Text>
					) : (
						<CheckboxGroup
							label="Permissions the token may use"
							columns
							options={verbs.map((verb) => ({ value: verb, label: verb }))}
							value={scopes}
							onChange={setScopes}
						/>
					)}
					{create.isError ? <Alert tone="error">{describeError(create.error).message}</Alert> : null}
				</Section>
			</form>
		</Section>
	);
}
