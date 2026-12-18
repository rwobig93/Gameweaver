import { useRouter } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Button, Spinner } from "@/components/ui";
import { MFA_CHALLENGE_PATH, MFA_ENROLL_PATH, sessionClient } from "@/features/shell";
import { ApiError, ErrorCodes } from "@/lib/api/errors";
import classes from "./AuthPage.module.css";
import { ssoFailureMessage } from "./api";

export interface SsoLandingProps {
	result: "ok" | "error" | undefined;
	reason: string | undefined;
	/** The flow the provider round trip belonged to: sign-in, linking or re-confirmation. */
	flow: string | undefined;
	/** Already validated with `cleanReturnTo`. */
	returnTo: string;
}

type Outcome = { state: "working" } | { state: "failed"; message: string };

/** Where the server sends the browser after a provider round trip: finishes the sign-in and goes on, or explains what failed. */
export function SsoLanding({ result, reason, flow, returnTo }: SsoLandingProps) {
	const router = useRouter();
	const [outcome, setOutcome] = useState<Outcome>(result === "ok" ? { state: "working" } : { state: "failed", message: ssoFailureMessage(reason) });

	useEffect(() => {
		if (result !== "ok") {
			return;
		}
		let cancelled = false;
		const finish = async (): Promise<void> => {
			sessionClient.invalidate();
			const search = `?return_to=${encodeURIComponent(returnTo)}`;
			try {
				const session = await sessionClient.load();
				if (cancelled) {
					return;
				}
				if (!session) {
					setOutcome({ state: "failed", message: ssoFailureMessage("session_mismatch") });
				} else if (session.session.mfa_enrollment_required) {
					router.history.replace(`${MFA_ENROLL_PATH}${search}`);
				} else {
					router.history.replace(returnTo);
				}
			} catch (error) {
				if (cancelled) {
					return;
				}
				if (error instanceof ApiError && error.code === ErrorCodes.mfaRequired) {
					router.history.replace(`${MFA_CHALLENGE_PATH}${search}`);
				} else {
					setOutcome({ state: "failed", message: ssoFailureMessage(undefined) });
				}
			}
		};
		void finish();
		return () => {
			cancelled = true;
		};
	}, [result, returnTo, router]);

	if (outcome.state === "working") {
		return (
			<p className={classes.muted} role="status">
				<Spinner /> Finishing sign-in
			</p>
		);
	}

	// Linking and re-confirming start from a signed-in page, so retrying goes back there; a sign-in goes back to the form
	const retryTo = flow === "link" || flow === "reauth" ? returnTo : `/login?return_to=${encodeURIComponent(returnTo)}`;

	return (
		<>
			<p role="alert" className={classes.alert}>
				{outcome.message}
			</p>
			<div>
				<Button variant="filled" onClick={() => router.history.push(retryTo)}>
					Try again
				</Button>
			</div>
		</>
	);
}
