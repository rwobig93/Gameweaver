import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { z } from "zod";
import { TroubleshootPage } from "@/features/admin/audit";
import { requireVerb } from "@/features/admin/guard";

const searchSchema = z.object({ request_id: z.string().trim().max(128).optional().catch(undefined) });

export const Route = createFileRoute("/_authed/admin/troubleshoot")({
	beforeLoad: ({ context }) => requireVerb(context.session, "audit.read"),
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => searchSchema.parse(search),
	staticData: { crumb: "Troubleshooting" },
	component: AdminTroubleshoot,
});

function AdminTroubleshoot() {
	return <TroubleshootPage requestId={Route.useSearch().request_id || undefined} />;
}
