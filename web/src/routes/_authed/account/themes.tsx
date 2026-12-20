import { createFileRoute } from "@tanstack/react-router";
import { AccountPage, ThemeEditor } from "@/features/account";

export const Route = createFileRoute("/_authed/account/themes")({
	staticData: { crumb: "Themes" },
	component: ThemesPage,
});

function ThemesPage() {
	return (
		<AccountPage title="Themes">
			<ThemeEditor />
		</AccountPage>
	);
}
