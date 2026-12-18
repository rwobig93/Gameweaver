import { createFileRoute } from "@tanstack/react-router";
import { NotFoundPage } from "@/features/shell";

// Unknown paths sit behind the sign-in check so an anonymous visitor learns nothing about which routes exist
export const Route = createFileRoute("/_authed/$")({
	staticData: { crumb: "Not found" },
	component: NotFoundPage,
});
