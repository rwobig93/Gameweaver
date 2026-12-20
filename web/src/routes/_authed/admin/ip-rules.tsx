import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { IpRulesPage } from "@/features/admin/ip-rules";

export const Route = createFileRoute("/_authed/admin/ip-rules")({
	beforeLoad: ({ context }) => requireVerb(context.session, "settings.manage"),
	staticData: { crumb: "IP rules" },
	component: IpRulesPage,
});
