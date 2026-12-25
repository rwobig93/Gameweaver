import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Alert, Button, Text, TextField } from "@/components/ui";
import classes from "./AuthPage.module.css";
import { accountErrorMessage, authApi } from "./api";

/** The same confirmation for every address, so the page cannot be used to find out which addresses have accounts. */
export const FORGOT_CONFIRMATION =
	"If that address belongs to an account, an email with a link to choose a new password is on its way. The link works for a limited time.";

/** Asks for a password reset email. */
export function ForgotPasswordForm() {
	const [email, setEmail] = useState("");
	const send = useMutation({
		mutationFn: () => authApi.forgotPassword(email.trim()),
		onError: () => undefined,
	});

	if (send.isSuccess) {
		return (
			<>
				<Alert tone="success">{FORGOT_CONFIRMATION}</Alert>
				<p className={classes.footer}>
					<Link to="/login">Back to sign in</Link>
				</p>
			</>
		);
	}

	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (email.trim() !== "" && !send.isPending) {
			send.mutate();
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			<Text tone="muted">Enter the email address of your account.</Text>
			{send.isError ? <Alert tone="error">{accountErrorMessage(send.error)}</Alert> : null}
			<TextField label="Email" name="email" type="email" autoComplete="email" required value={email} onChange={(event) => setEmail(event.target.value)} />
			<Button type="submit" variant="filled" pending={send.isPending} disabled={email.trim() === ""}>
				Send reset link
			</Button>
			<p className={classes.footer}>
				<Link to="/login">Back to sign in</Link>
			</p>
		</form>
	);
}
