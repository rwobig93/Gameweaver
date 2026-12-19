import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { GameDetail } from "@/features/games";

export const Route = createFileRoute("/_authed/games/$gameId")({
	staticData: { crumb: "Game" },
	component: GameRoute,
});

function GameRoute() {
	const { gameId } = Route.useParams();
	const navigate = useNavigate();
	return <GameDetail gameId={gameId} onDeleted={() => void navigate({ to: "/games" })} />;
}
