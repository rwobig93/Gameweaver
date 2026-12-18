import { createFileRoute, notFound } from "@tanstack/react-router";
import { lazy } from "react";
import { Main } from "@/features/shell";

// Development only: the guard and the dynamic import are removed from production builds
const StylePreview = import.meta.env.DEV ? lazy(() => import("@/features/theme/StylePreview").then((m) => ({ default: m.StylePreview }))) : null;

export const Route = createFileRoute("/__style")({
	beforeLoad: () => {
		if (!import.meta.env.DEV) {
			throw notFound();
		}
	},
	staticData: import.meta.env.DEV ? { crumb: "Style preview" } : {},
	component: () =>
		StylePreview ? (
			<Main>
				<StylePreview />
			</Main>
		) : null,
});
