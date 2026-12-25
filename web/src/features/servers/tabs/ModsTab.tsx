import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Alert, Badge, type BadgeTone, Button, ConfirmDestructive, EmptyState, ErrorState, Skeleton, Switch, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type ModItem, modsApi, type Server } from "../api";
import { useFailureToast } from "../notify";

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
		<Stack gap="lg">
			<Alert tone="warning" role="note">
				Mods run inside the game server with the same rights as the game. Only install mods you trust.
			</Alert>
			<Section
				title="Mods"
				flush
				actions={
					canWrite && updatable ? (
						<Button intent="warning" pending={updateAll.isPending} onClick={() => updateAll.mutate()}>
							Update all
						</Button>
					) : null
				}
			>
				{query.isPending ? (
					<div role="status" aria-label="Loading mods">
						<Skeleton shape="block" />
					</div>
				) : query.isError ? (
					<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
				) : (
					<SimpleTable
						caption={`Mods of ${server.name}`}
						rows={query.data}
						rowKey={(mod) => mod.id}
						empty={<EmptyState level={3} title="No mods" description="Install a Steam Workshop item by its id or link." />}
						columns={[
							{
								id: "mod",
								header: "Mod",
								primary: true,
								cell: (mod) => (
									<>
										{mod.name || mod.external_id}{" "}
										<Text as="span" tone="muted">
											({mod.source})
										</Text>
									</>
								),
							},
							{
								id: "state",
								header: "State",
								cell: (mod) => (
									<>
										<Badge tone={STATE_TONE[mod.state] ?? "neutral"}>{mod.state}</Badge>
										{mod.last_error ? (
											<Text as="span" tone="muted">
												{" "}
												{mod.last_error}
											</Text>
										) : null}
									</>
								),
							},
							{
								id: "version",
								header: "Version",
								cell: (mod) => (
									<>
										{mod.installed_version || "-"} {mod.update_available ? <Badge tone="warning">Update available</Badge> : null}
									</>
								),
							},
							{
								id: "enabled",
								header: "Enabled",
								cell: (mod) =>
									canWrite ? (
										<Switch
											label={`Enable ${mod.name || mod.external_id}`}
											hideLabel
											checked={mod.enabled}
											disabled={toggle.isPending}
											onCheckedChange={() => toggle.mutate(mod)}
										/>
									) : mod.enabled ? (
										"Yes"
									) : (
										"No"
									),
							},
							{
								id: "actions",
								header: "Actions",
								hideHeader: true,
								align: "end",
								cell: (mod) =>
									canWrite ? (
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
									) : null,
							},
						]}
					/>
				)}
			</Section>
			{canWrite ? (
				<Section title="Add a mod">
					<form
						aria-label="Install a mod"
						onSubmit={(event) => {
							event.preventDefault();
							install.mutate();
						}}
					>
						<Stack>
							<TextField
								label="Steam Workshop item id or link"
								value={workshop}
								maxLength={512}
								onChange={(event) => setWorkshop(event.target.value)}
								autoComplete="off"
								spellCheck={false}
							/>
							<div>
								<Button type="submit" intent="neutral" pending={install.isPending} disabled={workshop.trim() === ""}>
									Install mod
								</Button>
							</div>
						</Stack>
					</form>
				</Section>
			) : null}
		</Stack>
	);
}
