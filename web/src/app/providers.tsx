import { QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { Toaster } from "@/components/ui";
import { preferenceSync } from "@/features/account/preferenceSync";
import { ThemeBackground, ThemeProvider } from "@/features/theme";
import { queryClient } from "@/lib/api/queryClient";

export function AppProviders({ children }: { children: ReactNode }) {
	return (
		<ThemeProvider onPersist={preferenceSync.persist}>
			<ThemeBackground />
			<QueryClientProvider client={queryClient}>
				<Toaster>{children}</Toaster>
			</QueryClientProvider>
		</ThemeProvider>
	);
}
