import { createFileRoute } from "@tanstack/react-router";
import { CurrencyPage } from "@/features/currency";

export const Route = createFileRoute("/_authed/account/currency")({
	staticData: { crumb: "Currency" },
	component: CurrencyPage,
});
