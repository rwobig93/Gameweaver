import { useRouter } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Alert, Button } from "@/components/ui";
import { formatTime } from "@/lib/format/dateTime";
import type { ConnectionState } from "@/lib/ws/manager";
import { wsManager } from "@/lib/ws/manager";
import { useConnectionState } from "@/lib/ws/useConnectionState";
import { MFA_CHALLENGE_PATH } from "./authPaths";
import { cleanReturnTo } from "./returnTo";

/** Reconnect attempts after which the server counts as unreachable rather than briefly away. */
export const UNREACHABLE_AFTER_ATTEMPTS = 3;

function lastSeen(state: ConnectionState): string {
	return state.lastSeenAt === null ? "" : ` Last update at ${formatTime(state.lastSeenAt)}.`;
}

/** Counts down to `at`; hidden from assistive technology so the status region is not re-announced every second. */
function Countdown({ at }: { at: number }) {
	const [now, setNow] = useState(() => Date.now());
	useEffect(() => {
		const timer = window.setInterval(() => setNow(Date.now()), 1000);
		return () => window.clearInterval(timer);
	}, []);
	return <span aria-hidden="true"> in {Math.max(0, Math.ceil((at - now) / 1000))} s</span>;
}

/** Non-blocking notice for the realtime connection; hidden while live and while the first connection is being made. */
export function ConnectionBanner() {
	const state = useConnectionState();
	const router = useRouter();
	if (state.kind === "live" || state.kind === "connecting") {
		return null;
	}

	if (state.kind === "refused") {
		const needsMfa = state.reason === "mfa_outstanding";
		const returnTo = cleanReturnTo(router.state.location.href);
		return (
			<Alert
				tone="error"
				role="status"
				action={
					<Button
						onClick={() => {
							if (needsMfa) {
								router.history.push(`${MFA_CHALLENGE_PATH}?return_to=${encodeURIComponent(returnTo)}`);
							} else {
								void router.navigate({ to: "/login", search: { return_to: returnTo } });
							}
						}}
					>
						Sign in again
					</Button>
				}
			>
				{needsMfa ? "A second factor is required before live updates resume." : "Your session ended, so live updates stopped."}
			</Alert>
		);
	}

	const retry = <Button onClick={() => wsManager.retryNow()}>Retry now</Button>;
	if (state.kind === "offline") {
		return (
			<Alert tone="warning" action={retry}>
				{state.reason === "hidden" ? "Live updates are paused." : `You are offline.${lastSeen(state)}`}
			</Alert>
		);
	}

	const unreachable = state.attempt >= UNREACHABLE_AFTER_ATTEMPTS;
	return (
		<Alert tone="warning" action={retry}>
			{unreachable ? `Server unreachable.${lastSeen(state)}` : "Connection lost."} Reconnecting
			<Countdown key={state.nextAt} at={state.nextAt} />.
		</Alert>
	);
}
