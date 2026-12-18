import { lazy, Suspense } from "react";
import { ThemeBackground, ThemeProvider } from "@/features/theme";

const StylePreview = import.meta.env.DEV ? lazy(() => import("@/features/theme/StylePreview").then((m) => ({ default: m.StylePreview }))) : null;

export function App() {
	const showPreview = StylePreview !== null && window.location.pathname === "/__style";
	return (
		<ThemeProvider>
			<ThemeBackground />
			{showPreview && StylePreview ? (
				<Suspense fallback={null}>
					<StylePreview />
				</Suspense>
			) : (
				<main>
					<h1>Gameweaver</h1>
				</main>
			)}
		</ThemeProvider>
	);
}
