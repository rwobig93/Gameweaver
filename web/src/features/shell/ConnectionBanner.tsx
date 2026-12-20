import { useRouter } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui";
import { formatTime } from "@/lib/format/dateTime";
import type { ConnectionState } from "@/lib/ws/manager";
import { wsManager } from "@/lib/ws/manager";
import { useConnectionState } from "@/lib/ws/useConnectionState";
import { MFA_CHALLENGE_PATH } from "./authPaths";
import classes from "./ConnectionBanner.module.css";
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

/** Non-blocking top banner for the realtime connection; hidden while live and while the first connection is being made. */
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
			<div className={`${classes.banner} ${classes.refused}`} role="status">
				<span>{needsMfa ? "A second factor is required before live updates resume." : "Your session ended, so live updates stopped."}</span>
				<Button
					intent="primary"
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
			</div>
		);
	}

	if (state.kind === "offline") {
		return (
			<div className={classes.banner} role="status">
				<span>{state.reason === "hidden" ? "Live updates are paused." : `You are offline.${lastSeen(state)}`}</span>
				<Button onClick={() => wsManager.retryNow()}>Retry now</Button>
			</div>
		);
	}

	const unreachable = state.attempt >= UNREACHABLE_AFTER_ATTEMPTS;
	return (
		<div className={classes.banner} role="status">
			<span>
				{unreachable ? `Server unreachable.${lastSeen(state)}` : "Connection lost."} Reconnecting
				<Countdown key={state.nextAt} at={state.nextAt} />.
			</span>
			<Button onClick={() => wsManager.retryNow()}>Retry now</Button>
		</div>
	);
}
