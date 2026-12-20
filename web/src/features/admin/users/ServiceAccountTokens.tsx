import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Badge, Button, ConfirmDestructive, CopyButton, ErrorState, SectionHeader, Skeleton, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { PermissionChecklist } from "../roles/PermissionChecklist";
import { type CreatedToken, usersApi } from "./api";

/** The token text, its warnings and an acknowledgement that must be ticked before the text goes away. */
export function TokenSecret({ created, onDone }: { created: CreatedToken; onDone: () => void }) {
	const [acknowledged, setAcknowledged] = useState(false);
	return (
		<section className={classes.section} aria-label="New token">
			<SectionHeader title="Copy the token now" level={3} />
			<p className={classes.warning}>It is shown only once and cannot be read again.</p>
			<p className={classes.mono} data-testid="token-value">
				{created.value}
			</p>
			<div className={classes.actions}>
				<CopyButton text={created.value} label="Copy token" />
			</div>
			{created.warnings.length > 0 ? (
				<ul aria-label="Token warnings" className={classes.stack}>
					{created.warnings.map((warning) => (
						<li key={warning.code} role="alert" className={classes.warning}>
							{warning.message}
						</li>
					))}
				</ul>
			) : null}
			<label className={classes.check}>
				<input type="checkbox" checked={acknowledged} onChange={(event) => setAcknowledged(event.target.checked)} />
				<span>I have copied the token and stored it safely</span>
			</label>
			<div className={classes.actions}>
				<Button variant="filled" disabled={!acknowledged} onClick={onDone}>
					Done
				</Button>
			</div>
		</section>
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
		<section className={classes.section} aria-label="Tokens">
			<SectionHeader title="API tokens" level={3} />
			<p className={classes.hint}>
				Prefer a few scopes over many. A token cannot carry a permission the account does not hold, and a token covering every permission acts as a full
				administrator.
			</p>
			{created ? <TokenSecret created={created} onDone={() => setCreated(null)} /> : null}
			{query.isPending ? <Skeleton shape="block" /> : null}
			{query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
			) : (
				<ul className={classes.stack} aria-label="Issued tokens">
					{(query.data ?? []).map((token) => (
						<li key={token.id} className={classes.row}>
							<span>
								{token.name} <Badge tone={token.status === "active" ? "success" : "neutral"}>{token.status}</Badge>{" "}
								{token.admin_level ? <Badge tone="warning">Full admin access</Badge> : null}
								<span className={classes.muted}> expires {formatDate(token.expires_at)}</span>
							</span>
							{token.status === "active" ? (
								<ConfirmDestructive
									targetName={token.name}
									verb="Revoke"
									consequences="Anything using this token stops working."
									onConfirm={() => revoke.mutateAsync(token.id)}
									trigger={<Button intent="error">Revoke</Button>}
								/>
							) : null}
						</li>
					))}
				</ul>
			)}
			<ActionError error={revoke.error} />
			<form onSubmit={submit} className={classes.stack} aria-label="Issue a token">
				<div className={classes.filters}>
					<TextField label="Token name" required maxLength={64} value={name} onChange={(event) => setName(event.target.value)} />
					<TextField label="Lifetime in days" type="number" min={1} max={365} value={days} onChange={(event) => setDays(event.target.value)} />
				</div>
				<PermissionChecklist label="Token scopes" selected={scopes} onChange={setScopes} />
				<ActionError error={mint.error} />
				<div className={classes.actions}>
					<Button type="submit" variant="filled" pending={mint.isPending} disabled={name.trim() === "" || scopes.length === 0}>
						Issue token
					</Button>
				</div>
			</form>
		</section>
	);
}
