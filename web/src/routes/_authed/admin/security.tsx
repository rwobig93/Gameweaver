import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { SecurityPage } from "@/features/admin/security";

export const Route = createFileRoute("/_authed/admin/security")({
	beforeLoad: ({ context }) => requireVerb(context.session, null),
	staticData: { crumb: "Security" },
	component: SecurityPage,
});
