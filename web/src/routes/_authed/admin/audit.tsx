import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { AuditPage, auditSearchSchema } from "@/features/admin/audit";
import { requireVerb } from "@/features/admin/guard";

export const Route = createFileRoute("/_authed/admin/audit")({
	beforeLoad: ({ context }) => requireVerb(context.session, "audit.read"),
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => auditSearchSchema.parse(search),
	staticData: { crumb: "Audit" },
	component: AdminAudit,
});

function AdminAudit() {
	return <AuditPage search={Route.useSearch()} />;
}
