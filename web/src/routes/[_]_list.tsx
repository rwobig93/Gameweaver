import { createFileRoute, notFound } from "@tanstack/react-router";
import { lazy } from "react";
import { Main } from "@/features/shell";

// Development only: the guard and the dynamic import are removed from production builds
const ListPreview = import.meta.env.DEV ? lazy(() => import("@/components/data/ListPreview").then((m) => ({ default: m.ListPreview }))) : null;

export const Route = createFileRoute("/__list")({
	beforeLoad: () => {
		if (!import.meta.env.DEV) {
			throw notFound();
		}
	},
	staticData: import.meta.env.DEV ? { crumb: "List preview" } : {},
	component: () =>
		ListPreview ? (
			<Main>
				<ListPreview />
			</Main>
		) : null,
});
