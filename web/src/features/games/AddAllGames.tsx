import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { AlertDialog, Button, Checkbox, Text, useToast } from "@/components/ui";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { type CatalogEntry, catalogApi } from "./catalogApi";

function count(games: number): string {
	return games === 1 ? "1 game" : `${games} games`;
}

export interface AddAllGamesProps {
	/** The games of the catalog. */
	entries: readonly CatalogEntry[];
}

/** Adds every game of the catalog that is missing here, after a question, and leads to the run that does it. */
export function AddAllGames({ entries }: AddAllGamesProps) {
	const { toast } = useToast();
	const navigate = useNavigate();
	const allowed = useCan()("game.manage");
	const [asking, setAsking] = useState(false);
	const [withRemoved, setWithRemoved] = useState(false);
	const absent = entries.filter((entry) => !entry.added);
	const removed = absent.filter((entry) => entry.removed).length;
	const missing = absent.length - removed;
	const games = withRemoved ? absent.length : missing;
	const addAll = useMutation({
		mutationFn: () => catalogApi.addAll(withRemoved),
		onSuccess: (runId) => {
			setAsking(false);
			toast({ title: "Adding the games of the catalog", tone: "info" });
			void navigate({ to: "/admin/jobs/runs/$runId", params: { runId } });
		},
		onError: (error) => toast({ title: "Could not add the games", description: describeError(error).message, tone: "error" }),
	});

	if (!allowed || absent.length === 0) {
		return null;
	}
	return (
		<>
			<Button
				intent="neutral"
				onClick={() => {
					setWithRemoved(false);
					setAsking(true);
				}}
			>
				{missing > 0 ? `Add all (${missing})` : "Add all"}
			</Button>
			<AlertDialog
				open={asking}
				onOpenChange={setAsking}
				title="Add all games of the catalog?"
				description={`${count(games)} will be added. Nothing is downloaded before a game has a server, no license is accepted, and the games you have stay as they are.`}
				actionLabel={games > 0 ? `Add ${count(games)}` : "Add games"}
				actionDisabled={games === 0}
				actionPending={addAll.isPending}
				onAction={() => addAll.mutate()}
			>
				{removed > 0 ? (
					<Checkbox
						label={`Include removed games (${removed})`}
						hint="Games that somebody removed here stay away otherwise"
						checked={withRemoved}
						onCheckedChange={setWithRemoved}
					/>
				) : null}
				{missing === 0 ? <Text tone="muted">Every game that is missing here was removed by somebody</Text> : null}
			</AlertDialog>
		</>
	);
}
