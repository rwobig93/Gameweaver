import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdWarning } from "react-icons/md";
import {
	Badge,
	type BadgeTone,
	Button,
	ConfirmDestructive,
	EmptyState,
	ErrorState,
	SectionHeader,
	Skeleton,
	Switch,
	TextField,
	useToast,
} from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type ModItem, modsApi, type Server } from "../api";
import { useFailureToast } from "../notify";
import classes from "../Servers.module.css";

const STATE_TONE: Record<string, BadgeTone> = { installing: "info", installed: "success", failed: "error", uninstalling: "warning" };

/** Mods of one server. Installing, updating and removing needs write access to the server's files. */
export function ModsTab({ server, canWrite }: { server: Server; canWrite: boolean }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [workshop, setWorkshop] = useState("");
	const query = useQuery({ queryKey: queryKeys.servers.mods(server.id), queryFn: () => modsApi.list(server.id) });
	const refresh = (): void => {
		void client.invalidateQueries({ queryKey: queryKeys.servers.mods(server.id) });
		void client.invalidateQueries({ queryKey: queryKeys.servers.activity(server.id) });
	};
	const install = useMutation({
		mutationFn: () => modsApi.installWorkshop(server.id, workshop.trim()),
		onSuccess: () => {
			setWorkshop("");
			toast({ title: "Mod install started", description: "The server restarts if it is running.", tone: "success" });
			refresh();
		},
		onError: (error) => fail("Could not install the mod", error),
	});
	const updateAll = useMutation({
		mutationFn: () => modsApi.updateAll(server.id),
		onSuccess: (count) => {
			toast({ title: count === 0 ? "Every mod is current" : `Updating ${count} ${count === 1 ? "mod" : "mods"}`, tone: "success" });
			refresh();
		},
		onError: (error) => fail("Could not update the mods", error),
	});
	const toggle = useMutation({
		mutationFn: (mod: ModItem) => modsApi.patch(server.id, mod.id, { enabled: !mod.enabled }),
		onSuccess: refresh,
		onError: (error) => fail("Could not change the mod", error),
	});
	const uninstall = useMutation({
		mutationFn: (mod: ModItem) => modsApi.uninstall(server.id, mod.id),
		onSuccess: refresh,
		onError: (error) => {
			fail("Could not remove the mod", error);
			throw error;
		},
	});
	const updatable = query.data?.some((mod) => mod.update_available) ?? false;

	return (
		<div className={classes.stack}>
			<p className={classes.banner} role="note">
				<MdWarning aria-hidden="true" /> Mods run inside the game server with the same rights as the game. Only install mods you trust.
			</p>
			<SectionHeader
				title="Mods"
				level={2}
				actions={
					canWrite && updatable ? (
						<Button intent="warning" pending={updateAll.isPending} onClick={() => updateAll.mutate()}>
							Update all
						</Button>
					) : null
				}
			/>
			{query.isPending ? (
				<div role="status" aria-label="Loading mods">
					<Skeleton shape="block" />
				</div>
			) : query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : query.data.length === 0 ? (
				<EmptyState title="No mods" description="Install a Steam Workshop item by its id or link." />
			) : (
				<div className={classes.tableWrap}>
					<table className={classes.table}>
						<caption className="gw-sr-only">Mods of {server.name}</caption>
						<thead>
							<tr>
								<th scope="col">Mod</th>
								<th scope="col">State</th>
								<th scope="col">Version</th>
								<th scope="col">Enabled</th>
								<th scope="col">
									<span className="gw-sr-only">Actions</span>
								</th>
							</tr>
						</thead>
						<tbody>
							{query.data.map((mod) => (
								<tr key={mod.id}>
									<th scope="row">
										{mod.name || mod.external_id} <span className={classes.muted}>({mod.source})</span>
									</th>
									<td>
										<Badge tone={STATE_TONE[mod.state] ?? "neutral"}>{mod.state}</Badge>
										{mod.last_error ? <span className={classes.muted}> {mod.last_error}</span> : null}
									</td>
									<td>
										{mod.installed_version || "-"} {mod.update_available ? <Badge tone="warning">Update available</Badge> : null}
									</td>
									<td>
										{canWrite ? (
											<Switch
												label={`Enable ${mod.name || mod.external_id}`}
												checked={mod.enabled}
												disabled={toggle.isPending}
												onCheckedChange={() => toggle.mutate(mod)}
											/>
										) : mod.enabled ? (
											"Yes"
										) : (
											"No"
										)}
									</td>
									<td>
										{canWrite ? (
											<ConfirmDestructive
												trigger={
													<Button intent="error" aria-label={`Remove ${mod.name || mod.external_id}`}>
														Remove
													</Button>
												}
												targetName={mod.name || mod.external_id}
												verb="Remove"
												consequences="The files this mod placed are removed. The server restarts if it is running."
												onConfirm={() => uninstall.mutateAsync(mod)}
											/>
										) : null}
									</td>
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
			{canWrite ? (
				<form
					className={classes.stack}
					aria-label="Install a mod"
					onSubmit={(event) => {
						event.preventDefault();
						install.mutate();
					}}
				>
					<TextField
						label="Steam Workshop item id or link"
						value={workshop}
						maxLength={512}
						onChange={(event) => setWorkshop(event.target.value)}
						autoComplete="off"
						spellCheck={false}
					/>
					<div className={classes.row}>
						<Button type="submit" pending={install.isPending} disabled={workshop.trim() === ""}>
							Install mod
						</Button>
					</div>
				</form>
			) : null}
		</div>
	);
}
