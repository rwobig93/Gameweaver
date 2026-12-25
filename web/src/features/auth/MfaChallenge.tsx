import { useRouter } from "@tanstack/react-router";
import { Button, Text } from "@/components/ui";
import { MFA_ENROLL_PATH, MfaCodeForm, sessionClient } from "@/features/shell";
import classes from "./AuthPage.module.css";

export interface MfaChallengeProps {
	/** Already validated with `cleanReturnTo`. */
	returnTo: string;
}

/** Second step of a sign-in: the authenticator or recovery code that unlocks the session. */
export function MfaChallenge({ returnTo }: MfaChallengeProps) {
	const router = useRouter();
	const leave = async (): Promise<void> => {
		await sessionClient.logout().catch(() => undefined);
		router.history.push(`/login?return_to=${encodeURIComponent(returnTo)}`);
	};

	return (
		<>
			<Text tone="muted">Enter the code from your authenticator app to finish signing in.</Text>
			<MfaCodeForm
				focusOnMount
				stretch
				submitLabel="Verify"
				onVerified={(signedIn) => {
					sessionClient.invalidate();
					router.history.replace(signedIn.mfa_enrollment_required ? `${MFA_ENROLL_PATH}?return_to=${encodeURIComponent(returnTo)}` : returnTo);
				}}
			/>
			<div className={classes.footer}>
				<Button variant="text" intent="neutral" onClick={leave}>
					Sign in as someone else
				</Button>
			</div>
		</>
	);
}
