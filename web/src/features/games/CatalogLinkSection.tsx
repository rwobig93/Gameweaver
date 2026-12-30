import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, AlertDialog, Button, Dialog, DialogClose, ErrorState, Skeleton, Text, useToast } from "@/components/ui";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import type { Game } from "./api";
import { type CatalogLink, catalogApi } from "./catalogApi";
import { UNTESTED_EXPLANATION, UntestedBadge, useCatalogEntries } from "./Untested";

function count(n: number, one: string, many: string): string {
	return `${n} ${n === 1 ? one : many}`;
}

/** What a link does, in the order an admin has to care about it. */
function LinkChanges({ preview }: { preview: CatalogLink }) {
	return (
		<Stack>
			<Text>
				The default profile becomes the catalog entry <strong>{preview.entry_name}</strong> and is read only from then on. The game has{" "}
				{count(preview.servers, "server", "servers")}.
			</Text>
			{preview.moved ? (
				<Text>
					What you changed in the default profile moves to a new shared profile. {count(preview.servers_assigned, "server gets", "servers get")} it,
					and {count(preview.profiles_changed, "existing profile changes", "existing profiles change")} so servers keep their configuration.
				</Text>
			) : (
				<Text>The default profile holds no local changes.</Text>
			)}
			{preview.servers_with_new_issues > 0 ? (
				<Alert tone="warning" role="note">
					{count(preview.servers_with_new_issues, "server would get", "servers would get")} new configuration problems.
				</Alert>
			) : null}
			{preview.servers_missing_ports > 0 ? (
				<Alert tone="warning" role="note">
					{count(preview.servers_missing_ports, "server needs", "servers need")} a new port and the host has none free. Assign the ports yourself
					after linking.
					<ul aria-label="Servers without a port">
						{preview.missing_ports.map((server) => (
							<li key={server.server_id}>
								{server.server_name}: {server.roles.join(", ")}
							</li>
						))}
					</ul>
				</Alert>
			) : null}
			{preview.paths_changed.length > 0 ? (
				<Alert tone="warning" role="note">
					Servers may no longer find or read the files they have. Gameweaver does not move files on the host:
					<ul aria-label="Changed paths">
						{preview.paths_changed.map((path) => (
							<li key={path}>{path}</li>
						))}
					</ul>
				</Alert>
			) : null}
			{preview.not_moved.length > 0 ? (
				<Alert tone="warning" role="note">
					These changes are lost:
					<ul aria-label="Changes that are lost">
						{preview.not_moved.map((change) => (
							<li key={change.location}>
								<code>{change.location}</code>: {change.message}
							</li>
						))}
					</ul>
				</Alert>
			) : null}
		</Stack>
	);
}

function LinkDialog({ game, onClose }: { game: Game; onClose: () => void }) {
	const can = useCan();
	const client = useQueryClient();
	const { toast } = useToast();
	const preview = useQuery({
		queryKey: queryKeys.catalog.linkPreview(game.id),
		queryFn: () => catalogApi.linkPreview(game.id),
		retry: false,
		gcTime: 0,
		staleTime: 0,
	});
	const link = useMutation({
		mutationFn: (data: CatalogLink) => catalogApi.link(game.id, data),
		onSuccess: () => {
			toast({ title: `${game.name} now follows the catalog`, tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.catalog.all() });
			onClose();
		},
		onError: (error) => {
			toast({ title: "Could not link the game", description: describeError(error).message, tone: "error" });
			void preview.refetch();
		},
	});
	const needsSettings = (preview.data?.admin_reasons.length ?? 0) > 0 && !can("settings.manage");

	return (
		<Dialog
			open
			onOpenChange={(open) => !open && onClose()}
			title={`Link ${game.name} to the catalog`}
			description="Nothing is changed until you confirm."
			size="lg"
			footer={
				<>
					<DialogClose asChild>
						<Button intent="neutral">Cancel</Button>
					</DialogClose>
					<Button
						variant="filled"
						disabled={!preview.data || needsSettings}
						pending={link.isPending}
						onClick={() => preview.data && link.mutate(preview.data)}
					>
						Link game
					</Button>
				</>
			}
		>
			{preview.isPending ? (
				<div role="status" aria-label="Loading the preview">
					<Skeleton shape="block" />
				</div>
			) : preview.isError ? (
				<ErrorState message={describeError(preview.error).message} onRetry={() => void preview.refetch()} />
			) : (
				<>
					<LinkChanges preview={preview.data} />
					{needsSettings ? (
						<Alert tone="warning" role="note">
							Your changes hold parts only someone with the permission to manage settings may move: {preview.data.admin_reasons.join(", ")}.
						</Alert>
					) : null}
				</>
			)}
		</Dialog>
	);
}

const MANAGERS: Record<string, string> = {
	catalog: "This game follows the game catalog. It gets updates, and its default profile is read only",
	upstream: "This game follows an upstream catalog. It gets updates, and its default profile is read only",
	local: "This game does not follow a catalog. Its default profile is edited here and gets no catalog updates",
};

/** Whether a game follows a catalog, with linking and unlinking for those who may change games. */
export function CatalogLinkSection({ game }: { game: Game }) {
	const may = useCan()("game.manage");
	const client = useQueryClient();
	const { toast } = useToast();
	const [linking, setLinking] = useState(false);
	const entries = useCatalogEntries();
	const linked = game.managed_by !== "local";
	const entry = linked ? entries?.find((item) => item.id === game.catalog_entry_id) : entries?.find((item) => item.game_id === game.id);
	const unlink = useMutation({
		mutationFn: () => catalogApi.unlink(game.id),
		onSuccess: () => {
			toast({ title: `${game.name} no longer follows the catalog`, tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.catalog.all() });
		},
		onError: (error) => {
			toast({ title: "Could not unlink the game", description: describeError(error).message, tone: "error" });
			throw error;
		},
	});

	return (
		<Section title="Game catalog">
			<Text>{MANAGERS[game.managed_by] ?? MANAGERS.local}</Text>
			{linked && entry && !entry.tested ? (
				<Stack direction="row" gap="sm">
					<UntestedBadge />
					<Text tone="muted" size="sm">
						{UNTESTED_EXPLANATION}
					</Text>
				</Stack>
			) : null}
			{!linked && entries && !entry ? <Text tone="muted">The catalog has no entry for this game.</Text> : null}
			<Stack direction="row" gap="sm">
				{may && linked ? (
					<AlertDialog
						trigger={<Button intent="neutral">Unlink from the catalog</Button>}
						title={`Unlink ${game.name}?`}
						description="The default profile stays as it is and can be edited. The game gets no more catalog updates, and is not linked again by itself."
						actionLabel="Unlink"
						actionPending={unlink.isPending}
						onAction={() => unlink.mutate()}
					/>
				) : null}
				{may && !linked && entry ? (
					<Button intent="neutral" onClick={() => setLinking(true)}>
						Link to the catalog
					</Button>
				) : null}
			</Stack>
			{linking ? <LinkDialog game={game} onClose={() => setLinking(false)} /> : null}
		</Section>
	);
}
