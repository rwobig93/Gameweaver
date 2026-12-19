import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { GamesPage, gamesSearchSchema } from "@/features/games";

export const Route = createFileRoute("/_authed/games/")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => gamesSearchSchema.parse(search),
	staticData: { crumb: "Games" },
	component: GamesPage,
});
