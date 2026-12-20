import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { type FormEvent, useState } from "react";
import { Badge, Button, CopyButton, ErrorState, Skeleton, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import classes from "./Account.module.css";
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
	const toggle = (verb: string): void => setScopes((current) => (current.includes(verb) ? current.filter((entry) => entry !== verb) : [...current, verb]));

	let list: ReactNode;
	if (query.isPending) {
		list = <Skeleton shape="block" />;
	} else if (query.isError) {
		const error = describeError(query.error);
		list = <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	} else {
		list =
			query.data.length === 0 ? (
				<p className={classes.muted}>No API tokens.</p>
			) : (
				<table className={classes.table}>
					<caption className="gw-sr-only">API tokens</caption>
					<thead>
						<tr>
							<th scope="col">Name</th>
							<th scope="col">Expires</th>
							<th scope="col">Last used</th>
							<th scope="col">
								<span className="gw-sr-only">Actions</span>
							</th>
						</tr>
					</thead>
					<tbody>
						{query.data.map((token) => (
							<tr key={token.id}>
								<th scope="row">
									{token.name} <code>gw_{token.id}</code> {token.status === "active" ? null : <Badge tone="neutral">{token.status}</Badge>}
									{token.admin_level ? <Badge tone="warning">Full admin access</Badge> : null}
								</th>
								<td>{when(token.expires_at)}</td>
								<td>{when(token.last_used_at)}</td>
								<td>
									{token.status === "active" ? (
										<Button
											intent="error"
											pending={revoke.isPending && revoke.variables === token.id}
											onClick={() => revoke.mutate(token.id)}
										>
											Revoke
										</Button>
									) : null}
								</td>
							</tr>
						))}
					</tbody>
				</table>
			);
	}

	return (
		<section className={classes.section} aria-label="API tokens">
			<h2>API tokens</h2>
			{created ? (
				<div role="status" className={classes.stack}>
					<p>
						<strong>{created.token.name}</strong> was created. Copy it now; it is not shown again.
					</p>
					<code className={classes.tokenValue}>{created.value}</code>
					<CopyButton text={created.value} label="Copy token" />
					{created.warnings.map((warning) => (
						<p key={warning.code} className={classes.warning}>
							{warning.message}
						</p>
					))}
				</div>
			) : null}
			{list}
			<form className={classes.form} onSubmit={submit}>
				<TextField label="Token name" value={name} maxLength={64} required onChange={(event) => setName(event.target.value)} />
				<TextField label="Lifetime in days (1 to 365)" type="number" min={1} max={365} value={days} onChange={(event) => setDays(event.target.value)} />
				<fieldset>
					<legend>Permissions the token may use</legend>
					{verbs.length === 0 ? <p className={classes.muted}>Your account holds no permissions a token could use.</p> : null}
					{verbs.map((verb) => (
						<label key={verb} className={classes.row}>
							<input type="checkbox" checked={scopes.includes(verb)} onChange={() => toggle(verb)} /> {verb}
						</label>
					))}
				</fieldset>
				{create.isError ? (
					<p role="alert" className={classes.error}>
						{describeError(create.error).message}
					</p>
				) : null}
				<Button type="submit" variant="filled" pending={create.isPending} disabled={name.trim().length === 0 || scopes.length === 0}>
					Create token
				</Button>
			</form>
		</section>
	);
}
