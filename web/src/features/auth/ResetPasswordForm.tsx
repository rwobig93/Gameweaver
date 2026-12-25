import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Alert, Button, Text } from "@/components/ui";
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
				<Alert tone="success">Your password was changed. Sign in with the new password.</Alert>
				<Button asChild variant="filled">
					<Link to="/login">Go to sign in</Link>
				</Button>
			</>
		);
	}

	if (token === null) {
		return (
			<>
				<Alert tone="error">This link is incomplete. Open the link from the email again, or ask for a new one.</Alert>
				<Button asChild>
					<Link to="/forgot-password">Request a new link</Link>
				</Button>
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
					<Alert tone="error">{accountErrorMessage(reset.error)}</Alert>
					<Text tone="muted" size="sm">
						A link works once and for a limited time. <Link to="/forgot-password">Request a new link</Link> if this one no longer works.
					</Text>
				</>
			) : null}
			<PasswordStrengthField label="New password" value={password} onValueChange={setPassword} />
			<Button type="submit" variant="filled" pending={reset.isPending} disabled={!ready}>
				Set new password
			</Button>
		</form>
	);
}
