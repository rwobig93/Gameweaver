import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, Select, Skeleton, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type Grant, serversApi } from "../api";
import { useFailureToast } from "../notify";
import classes from "../Servers.module.css";

const LEVELS = ["view", "start", "stop", "configure", "edit", "permission", "admin"] as const;

function levelOf(permission: string): string {
	return permission.startsWith("level:") ? `${permission.slice(6)} level` : permission;
}

function AddGrant({ serverId }: { serverId: string }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [type, setType] = useState<"user" | "role">("role");
	const [principal, setPrincipal] = useState("");
	const [level, setLevel] = useState<(typeof LEVELS)[number]>("view");
	const roles = useQuery({ queryKey: queryKeys.servers.roles(), queryFn: () => serversApi.roles(), retry: false });
	const add = useMutation({
		mutationFn: () => serversApi.addGrant(serverId, type, principal.trim(), `level:${level}`),
		onSuccess: () => {
			setPrincipal("");
			toast({ title: "Grant added", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.grants(serverId) });
		},
		onError: (error) => fail("Could not add the grant", error),
	});
	return (
		<form
			className={classes.stack}
			aria-label="Add a grant"
			onSubmit={(event) => {
				event.preventDefault();
				add.mutate();
			}}
		>
			<div className={classes.fields}>
				<Select
					label="Grant to"
					value={type}
					options={[
						{ value: "role", label: "A role" },
						{ value: "user", label: "A user" },
					]}
					onValueChange={(next) => {
						setType(next === "user" ? "user" : "role");
						setPrincipal("");
					}}
				/>
				{type === "role" && roles.data ? (
					<Select
						label="Role"
						{...(principal ? { value: principal } : {})}
						placeholder="Choose a role"
						options={roles.data.map((role) => ({ value: role.id, label: role.name }))}
						onValueChange={setPrincipal}
					/>
				) : (
					<TextField
						label={type === "role" ? "Role id" : "User id"}
						value={principal}
						onChange={(event) => setPrincipal(event.target.value)}
						autoComplete="off"
						spellCheck={false}
					/>
				)}
				<Select
					label="Level"
					value={level}
					options={LEVELS.map((item) => ({ value: item, label: item }))}
					onValueChange={(next) => setLevel(LEVELS.find((item) => item === next) ?? "view")}
				/>
			</div>
			<div className={classes.row}>
				<Button type="submit" pending={add.isPending} disabled={principal.trim() === ""}>
					Add grant
				</Button>
			</div>
		</form>
	);
}

/** Grants on one server, by role and by user, each with its level; changing them needs the permissions verb. */
export function PermissionsTab({ serverId, canManage }: { serverId: string; canManage: boolean }) {
	const client = useQueryClient();
	const fail = useFailureToast();
	const query = useQuery({ queryKey: queryKeys.servers.grants(serverId), queryFn: () => serversApi.grants(serverId), retry: false });
	const remove = useMutation({
		mutationFn: (grant: Grant) => serversApi.removeGrant(grant.id),
		onSuccess: () => void client.invalidateQueries({ queryKey: queryKeys.servers.grants(serverId) }),
		onError: (error) => {
			fail("Could not remove the grant", error);
			throw error;
		},
	});
	if (query.isPending) {
		return (
			<div role="status" aria-label="Loading grants">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	return (
		<div className={classes.stack}>
			{query.data.length === 0 ? (
				<EmptyState title="No grants" description="Only administrators and the owner can use this server until a grant is added." />
			) : (
				<div className={classes.tableWrap}>
					<table className={classes.table}>
						<caption className="gw-sr-only">Grants on this server</caption>
						<thead>
							<tr>
								<th scope="col">Who</th>
								<th scope="col">Permission</th>
								<th scope="col">Since</th>
								{canManage ? (
									<th scope="col">
										<span className="gw-sr-only">Actions</span>
									</th>
								) : null}
							</tr>
						</thead>
						<tbody>
							{query.data.map((grant) => (
								<tr key={grant.id}>
									<th scope="row">
										{grant.principal_type} <code>{grant.principal_id}</code> {grant.owner ? <Badge tone="primary">Owner</Badge> : null}
									</th>
									<td>{levelOf(grant.permission)}</td>
									<td>{new Date(grant.created_at).toLocaleDateString()}</td>
									{canManage ? (
										<td>
											{grant.owner ? null : (
												<ConfirmDestructive
													trigger={
														<Button intent="error" aria-label={`Remove grant of ${grant.principal_type} ${grant.principal_id}`}>
															Remove
														</Button>
													}
													targetName={`${grant.principal_type} ${grant.principal_id}`}
													verb="Remove"
													consequences="The grant is removed. Access that comes from other grants stays."
													onConfirm={() => remove.mutateAsync(grant)}
												/>
											)}
										</td>
									) : null}
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
			{canManage ? <AddGrant serverId={serverId} /> : null}
		</div>
	);
}
