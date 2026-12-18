import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button } from "@/components/ui";
import classes from "./AuthPage.module.css";
import { accountErrorMessage, authApi } from "./api";
import { PasswordStrengthField } from "./PasswordStrengthField";
import { passwordStrength } from "./passwordStrength";
import { useFragmentToken } from "./useFragmentToken";

/** Sets a new password with the token from the emailed link's fragment. */
export function ResetPasswordForm() {
	const token = useFragmentToken();
	const [password, setPassword] = useState("");
	const reset = useMutation({
		mutationFn: (value: string) => authApi.resetPassword(value, password),
		onError: () => undefined,
	});

	if (reset.isSuccess) {
		return (
			<>
				<p role="status">Your password was changed. Sign in with the new password.</p>
				<p>
					<Link to="/login">Go to sign in</Link>
				</p>
			</>
		);
	}

	if (token === null) {
		return (
			<>
				<p role="alert" className={classes.alert}>
					This link is incomplete. Open the link from the email again, or ask for a new one.
				</p>
				<p>
					<Link to="/forgot-password">Request a new link</Link>
				</p>
			</>
		);
	}

	const ready = passwordStrength(password).acceptable;
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (ready && !reset.isPending) {
			reset.mutate(token);
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			{reset.isError ? (
				<>
					<p role="alert" className={classes.alert}>
						{accountErrorMessage(reset.error)}
					</p>
					<p className={classes.muted}>
						A link works once and for a limited time. <Link to="/forgot-password">Request a new link</Link> if this one no longer works.
					</p>
				</>
			) : null}
			<PasswordStrengthField label="New password" value={password} onValueChange={setPassword} />
			<Button type="submit" variant="filled" pending={reset.isPending} disabled={!ready}>
				Set new password
			</Button>
		</form>
	);
}
