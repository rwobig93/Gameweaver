import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Badge, Button, ConfirmDestructive, ErrorState, Skeleton } from "@/components/ui";
import { sessionClient } from "@/features/shell/session";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import classes from "./Account.module.css";
import { accountApi } from "./api";

function when(iso: string): string {
	return formatDateTime(iso);
}

/** The account's browser sessions with revoke, and a way to sign out everywhere. */
export function SessionsList() {
	const queryClient = useQueryClient();
	const router = useRouter();
	const query = useQuery({ queryKey: queryKeys.account.sessions(), queryFn: () => accountApi.sessions(), retry: false });
	const revoke = useMutation({
		mutationFn: (id: string) => accountApi.revokeSession(id),
		onSuccess: () => queryClient.invalidateQueries({ queryKey: queryKeys.account.sessions() }),
	});

	const logOutEverywhere = async (): Promise<void> => {
		await accountApi.logOutEverywhere();
		sessionClient.invalidate();
		await router.navigate({ to: "/login" });
	};

	let body: ReactNode;
	if (query.isPending) {
		body = <Skeleton shape="block" />;
	} else if (query.isError) {
		const error = describeError(query.error);
		body = <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	} else {
		body = (
			<table className={classes.table}>
				<caption className="gw-sr-only">Signed-in sessions</caption>
				<thead>
					<tr>
						<th scope="col">Device</th>
						<th scope="col">Address</th>
						<th scope="col">Started</th>
						<th scope="col">Last active</th>
						<th scope="col">
							<span className="gw-sr-only">Actions</span>
						</th>
					</tr>
				</thead>
				<tbody>
					{query.data.map((entry) => (
						<tr key={entry.id}>
							<th scope="row">
								{entry.user_agent ?? "Unknown client"} {entry.current ? <Badge tone="primary">This session</Badge> : null}
							</th>
							<td>{entry.ip ?? "Unknown"}</td>
							<td>{when(entry.created_at)}</td>
							<td>{when(entry.last_seen_at)}</td>
							<td>
								{entry.current ? null : (
									<Button intent="error" pending={revoke.isPending && revoke.variables === entry.id} onClick={() => revoke.mutate(entry.id)}>
										Revoke
									</Button>
								)}
							</td>
						</tr>
					))}
				</tbody>
			</table>
		);
	}

	return (
		<section className={classes.section} aria-label="Sessions">
			<h2>Sessions</h2>
			{body}
			{revoke.isError ? (
				<p role="alert" className={classes.error}>
					{describeError(revoke.error).message}
				</p>
			) : null}
			<div className={classes.row}>
				<ConfirmDestructive
					trigger={<Button intent="error">Log out everywhere</Button>}
					targetName="every session"
					verb="Log out"
					consequences="Every browser signed in to this account, including this one, is signed out."
					onConfirm={logOutEverywhere}
				/>
			</div>
		</section>
	);
}
