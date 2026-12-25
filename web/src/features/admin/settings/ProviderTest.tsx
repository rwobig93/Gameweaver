import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui";
import { adminSettingsApi, type ProviderView } from "./api";

const POLL_MS = 3000;
const GIVE_UP_MS = 2 * 60_000;

/** Opens the provider's sign-in in a new tab, then watches for the Admin's first successful sign-in to report the result. */
export function ProviderTest({ provider, onVerified }: { provider: ProviderView; onVerified?: () => void }) {
	const [waiting, setWaiting] = useState(false);
	const [outcome, setOutcome] = useState<"verified" | "timeout" | null>(null);
	const baseline = useRef(provider.admin_verified_at);

	useEffect(() => {
		if (!waiting) {
			return;
		}
		const started = Date.now();
		const timer = window.setInterval(() => {
			void adminSettingsApi
				.providers()
				.then((all) => {
					const current = all.find((candidate) => candidate.id === provider.id);
					if (current?.admin_verified_at && current.admin_verified_at !== baseline.current) {
						setOutcome("verified");
						setWaiting(false);
						onVerified?.();
					} else if (Date.now() - started > GIVE_UP_MS) {
						setOutcome("timeout");
						setWaiting(false);
					}
				})
				.catch(() => undefined);
		}, POLL_MS);
		return () => window.clearInterval(timer);
	}, [waiting, provider.id, onVerified]);

	const start = (): void => {
		baseline.current = provider.admin_verified_at;
		setOutcome(null);
		setWaiting(true);
		window.open(`/api/v1/auth/oidc/${encodeURIComponent(provider.slug)}/start`, "_blank", "noopener");
	};

	return (
		<span>
			<Button intent="neutral" onClick={start} pending={waiting} disabled={!provider.enabled}>
				Test login
			</Button>
			{outcome === "verified" ? (
				<span role="status"> The test sign-in worked.</span>
			) : outcome === "timeout" ? (
				<span role="alert"> No sign-in was seen. Check the provider settings and try again.</span>
			) : waiting ? (
				<span role="status"> Waiting for the sign-in in the new tab.</span>
			) : null}
		</span>
	);
}
