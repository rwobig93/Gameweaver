import { useEffect, useState } from "react";
import { Button } from "@/components/ui";
import { SmtpSettingsForm } from "@/features/email";
import { sessionClient } from "@/features/shell";
import classes from "./AuthPage.module.css";
import type { SetupStepProps } from "./SetupSteps";

/** Second setup step: outgoing email. Finishing needs a delivered test message; the admin can postpone it and a banner reminds them. */
export function SetupSmtpStep({ onDone }: SetupStepProps) {
	const [verified, setVerified] = useState(false);
	const [email, setEmail] = useState<string | null>(null);

	useEffect(() => {
		sessionClient.load().then(
			(session) => setEmail(session?.user.email ?? ""),
			() => setEmail(""),
		);
	}, []);

	return (
		<div className={classes.form}>
			<p className={classes.muted}>
				Gameweaver sends invitations, password resets and address confirmations by email. Enter your mail server, check the connection and send yourself
				a test message.
			</p>
			{email === null ? null : <SmtpSettingsForm defaultRecipient={email} onVerifiedChange={setVerified} />}
			<Button variant="filled" intent="success" disabled={!verified} onClick={onDone}>
				Finish
			</Button>
			<Button intent="secondary" onClick={onDone}>
				Do this later
			</Button>
			<p className={classes.muted}>
				If you do this later, a banner reminds you until the email settings are verified, and invitations stay off until then. You can still sign in
				with the admin account.
			</p>
		</div>
	);
}
