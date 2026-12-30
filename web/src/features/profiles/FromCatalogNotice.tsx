import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Stack } from "@/components/layout";
import { Alert, Button, useToast } from "@/components/ui";
import type { Game } from "@/features/games/api";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { profilesApi } from "./api";

export interface FromCatalogNoticeProps {
	game: Game;
	/** Called with the id of a new shared profile. */
	onCreated?: ((profileId: string) => void) | undefined;
}

/** Why the default profile of a linked game cannot be edited, and where to change things instead. */
export function FromCatalogNotice({ game, onCreated }: FromCatalogNoticeProps) {
	const can = useCan();
	const client = useQueryClient();
	const { toast } = useToast();
	const create = useMutation({
		mutationFn: () => profilesApi.createShared(game.id, `${game.name} changes`.slice(0, 128)),
		onSuccess: (profile) => {
			void client.invalidateQueries({ queryKey: queryKeys.catalog.profiles() });
			toast({ title: "Shared profile created", description: "Choose it on each server that should use it.", tone: "success" });
			onCreated?.(profile.id);
		},
		onError: (error) => toast({ title: "Could not create the profile", description: describeError(error).message, tone: "error" }),
	});

	return (
		<Alert tone="info" role="note" title="This default profile is read only">
			<p>
				{game.managed_by === "upstream" ? "The upstream catalog" : "The game catalog"} writes it, so that updates reach your servers. A shared profile
				or a server&apos;s own settings keep your changes through every update.
			</p>
			<Stack direction="row" gap="sm">
				<Button asChild intent="neutral">
					<Link to="/servers" search={{ game_id: game.id }}>
						Change for one server
					</Link>
				</Button>
				{can("profile.edit") || can("game.manage") ? (
					<Button intent="neutral" pending={create.isPending} onClick={() => create.mutate()}>
						Make a shared profile
					</Button>
				) : null}
				{can("game.manage") ? (
					<Button asChild intent="neutral">
						<Link to="/games/$gameId" params={{ gameId: game.id }}>
							Unlink on the game page
						</Link>
					</Button>
				) : null}
			</Stack>
		</Alert>
	);
}
