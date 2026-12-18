import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, TextField } from "@/components/ui";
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
				<p role="status">{FORGOT_CONFIRMATION}</p>
				<p>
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
			<p className={classes.muted}>Enter the email address of your account.</p>
			{send.isError ? (
				<p role="alert" className={classes.alert}>
					{accountErrorMessage(send.error)}
				</p>
			) : null}
			<TextField label="Email" name="email" type="email" autoComplete="email" required value={email} onChange={(event) => setEmail(event.target.value)} />
			<Button type="submit" variant="filled" pending={send.isPending} disabled={email.trim() === ""}>
				Send reset link
			</Button>
			<p className={classes.muted}>
				<Link to="/login">Back to sign in</Link>
			</p>
		</form>
	);
}
