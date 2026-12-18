import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, TextField } from "@/components/ui";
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
				<p role="status">Your account is ready. Sign in with your new username and password.</p>
				<p>
					<Link to="/login">Go to sign in</Link>
				</p>
			</>
		);
	}

	if (token === null) {
		return (
			<p role="alert" className={classes.alert}>
				This invitation link is incomplete. Open the link from the email again, or ask for a new invitation.
			</p>
		);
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
					<p role="alert" className={classes.alert}>
						{accountErrorMessage(accept.error)}
					</p>
					<p className={classes.muted}>
						An invitation works once and for a limited time. Ask the person who invited you for a new one if it no longer works.
					</p>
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
