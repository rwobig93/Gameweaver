import { createFileRoute } from "@tanstack/react-router";
import { SettingsForm } from "@/features/admin/settings";

export const Route = createFileRoute("/_authed/admin/settings")({
	staticData: { crumb: "Settings" },
	component: SettingsForm,
});
