import { createFileRoute, notFound, useRouter } from "@tanstack/react-router";
import { AuthPage, authApi, SetupSteps } from "@/features/auth";

export const Route = createFileRoute("/setup")({
	beforeLoad: async () => {
		if (!(await authApi.isSetupRequired())) {
			throw notFound();
		}
	},
	staticData: { crumb: "Set up Gameweaver" },
	component: SetupPage,
});

function SetupPage() {
	const router = useRouter();
	return (
		<AuthPage heading="Set up Gameweaver" width="wide">
			<SetupSteps onFinished={() => router.history.push("/")} />
		</AuthPage>
	);
}
