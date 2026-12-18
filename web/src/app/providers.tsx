import type { ReactNode } from "react";
import { ThemeBackground, ThemeProvider } from "@/features/theme";

export function AppProviders({ children }: { children: ReactNode }) {
	return (
		<ThemeProvider>
			<ThemeBackground />
			{children}
		</ThemeProvider>
	);
}
