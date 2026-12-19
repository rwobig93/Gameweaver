import { lazy, Suspense } from "react";
import { Skeleton } from "@/components/ui";
import type { XtermViewProps } from "./XtermTerminal";

const Terminal = lazy(() => import("./XtermTerminal"));

/** Lazy-loaded interactive terminal; the xterm.js bundle is fetched when first rendered. */
export function XtermView(props: XtermViewProps) {
	return (
		<Suspense fallback={<Skeleton shape="block" />}>
			<Terminal {...props} />
		</Suspense>
	);
}
