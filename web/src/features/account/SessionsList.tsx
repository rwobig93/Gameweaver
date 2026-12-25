import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { SimpleTable } from "@/components/data";
import { Section } from "@/components/layout";
import { Alert, Badge, Button, ConfirmDestructive, ErrorState, Skeleton } from "@/components/ui";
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
			<SimpleTable
				caption="Signed-in sessions"
				rows={query.data}
				rowKey={(entry) => entry.id}
				columns={[
					{
						id: "device",
						header: "Device",
						primary: true,
						cell: (entry) => (
							<>
								{entry.user_agent ?? "Unknown client"} {entry.current ? <Badge tone="primary">This session</Badge> : null}
							</>
						),
					},
					{ id: "address", header: "Address", cell: (entry) => <span className={classes.nowrap}>{entry.ip ?? "Unknown"}</span> },
					{ id: "started", header: "Started", cell: (entry) => when(entry.created_at) },
					{ id: "active", header: "Last active", cell: (entry) => when(entry.last_seen_at) },
					{
						id: "actions",
						header: "Actions",
						hideHeader: true,
						align: "end",
						cell: (entry) =>
							entry.current ? null : (
								<Button
									intent="error"
									className={classes.nowrap}
									pending={revoke.isPending && revoke.variables === entry.id}
									onClick={() => revoke.mutate(entry.id)}
								>
									Revoke
								</Button>
							),
					},
				]}
			/>
		);
	}

	return (
		<Section
			title="Sessions"
			flush={query.isSuccess}
			footer={
				<ConfirmDestructive
					trigger={<Button intent="error">Log out everywhere</Button>}
					targetName="every session"
					verb="Log out"
					consequences="Every browser signed in to this account, including this one, is signed out."
					onConfirm={logOutEverywhere}
				/>
			}
		>
			{body}
			{revoke.isError ? <Alert tone="error">{describeError(revoke.error).message}</Alert> : null}
		</Section>
	);
}
