import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Alert, Button, Text, TextField } from "@/components/ui";
import classes from "./AuthPage.module.css";
import { accountErrorMessage, authApi } from "./api";
import { PasswordStrengthField } from "./PasswordStrengthField";
import { passwordStrength } from "./passwordStrength";
import { useFragmentToken } from "./useFragmentToken";

/** Creates the invited account: the person picks a username and password; the address is already confirmed. */
export function AcceptInvitationForm() {
	const token = useFragmentToken();
	const [username, setUsername] = useState("");
	const [password, setPassword] = useState("");
	const accept = useMutation({
		mutationFn: (value: string) => authApi.acceptInvitation({ token: value, username: username.trim(), password }),
		onError: () => undefined,
	});

	if (accept.isSuccess) {
		return (
			<>
				<Alert tone="success">Your account is ready. Sign in with your new username and password.</Alert>
				<Button asChild variant="filled">
					<Link to="/login">Go to sign in</Link>
				</Button>
			</>
		);
	}

	if (token === null) {
		return <Alert tone="error">This invitation link is incomplete. Open the link from the email again, or ask for a new invitation.</Alert>;
	}

	const ready = username.trim() !== "" && passwordStrength(password).acceptable;
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (ready && !accept.isPending) {
			accept.mutate(token);
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			{accept.isError ? (
				<>
					<Alert tone="error">{accountErrorMessage(accept.error)}</Alert>
					<Text tone="muted" size="sm">
						An invitation works once and for a limited time. Ask the person who invited you for a new one if it no longer works.
					</Text>
				</>
			) : null}
			<TextField
				label="Username"
				name="username"
				autoComplete="username"
				autoCapitalize="off"
				spellCheck={false}
				required
				value={username}
				onChange={(event) => setUsername(event.target.value)}
			/>
			<PasswordStrengthField value={password} onValueChange={setPassword} />
			<Button type="submit" variant="filled" pending={accept.isPending} disabled={!ready}>
				Create account
			</Button>
		</form>
	);
}
