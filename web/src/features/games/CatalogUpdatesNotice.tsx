import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Stack } from "@/components/layout";
import { Alert, AlertDialog, Button, Text, useToast } from "@/components/ui";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type CatalogUpdate, catalogApi } from "./catalogApi";

const REASONS: Record<CatalogUpdate["reason"], string> = {
	new_issues: "Some servers would get configuration problems. Change the profile that causes them; the next sync tries again",
	missing_ports: "Some servers need a new port and their host has none free. Assign one or widen the port range; the next sync tries again",
	paths_changed:
		"Files such as saves would be looked for in another place, or the game would come from another Steam branch and may not read its saves. Gameweaver does not move files on the host. Back up the servers first",
	refused: "This Gameweaver refuses the new version",
};

function WaitingUpdate({ update }: { update: CatalogUpdate }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const accept = useMutation({
		mutationFn: () => catalogApi.accept(update.game_id, update.digest),
		onSuccess: () => toast({ title: `${update.game_name} updated`, tone: "success" }),
		onError: (error) => {
			toast({ title: `Could not update ${update.game_name}`, description: describeError(error).message, tone: "error" });
			throw error;
		},
		onSettled: () => void client.invalidateQueries({ queryKey: queryKeys.catalog.all() }),
	});

	return (
		<li>
			<Stack gap="sm">
				<Text>
					<Link to="/games/$gameId" params={{ gameId: update.game_id }}>
						{update.game_name}
					</Link>
					{update.held_at ? ` (waiting since ${formatDateTime(update.held_at)})` : ""}: {REASONS[update.reason]}
				</Text>
				<ul aria-label={`Why the update of ${update.game_name} waits`}>
					{update.details.map((detail) => (
						<li key={detail.server_id ?? "game"}>
							{detail.server_id ? (
								<Link to="/servers/$serverId" params={{ serverId: detail.server_id }}>
									{detail.server_name}
								</Link>
							) : (
								"The game"
							)}
							: {detail.problems.join("; ")}
						</li>
					))}
					{update.hidden_servers > 0 ? (
						<li>
							{update.hidden_servers} more {update.hidden_servers === 1 ? "server" : "servers"} you cannot see
						</li>
					) : null}
				</ul>
				{update.reason === "paths_changed" ? (
					<div>
						<AlertDialog
							trigger={<Button intent="neutral">Accept the update of {update.game_name}</Button>}
							title={`Accept the update of ${update.game_name}?`}
							description="The files of existing servers are not moved. Move them on their hosts first, or the servers start without their old saves and settings."
							actionLabel="Accept update"
							actionPending={accept.isPending}
							onAction={() => accept.mutate()}
						/>
					</div>
				) : null}
			</Stack>
		</li>
	);
}

/** Catalog updates that were not applied, for people who may change games; nothing when there are none. */
export function CatalogUpdatesNotice({ gameId }: { gameId?: string }) {
	const may = useCan()("game.manage");
	const query = useQuery({ queryKey: queryKeys.catalog.updates(), queryFn: () => catalogApi.updates(), enabled: may, retry: false });
	if (!may) {
		return null;
	}
	if (query.isError) {
		return <Alert tone="error">Could not check for waiting catalog updates: {describeError(query.error).message}</Alert>;
	}
	const waiting = (query.data ?? []).filter((update) => !gameId || update.game_id === gameId);
	if (waiting.length === 0) {
		return null;
	}
	return (
		<Alert tone="warning" role="note" title="Catalog updates that were not applied">
			<ul aria-label="Waiting catalog updates">
				{waiting.map((update) => (
					<WaitingUpdate key={update.game_id} update={update} />
				))}
			</ul>
		</Alert>
	);
}
