import { useMutation } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, PasswordField, TextField } from "@/components/ui";
import { MFA_CHALLENGE_PATH, MFA_ENROLL_PATH, sessionClient } from "@/features/shell";
import classes from "./AuthPage.module.css";
import { authApi, loginErrorMessage } from "./api";

export interface LoginFormProps {
	/** Already validated with `cleanReturnTo`. */
	returnTo: string;
	/** The page was opened as `/login?local=1`, which the server needs while password sign-in is limited to it. */
	local: boolean;
}

export function LoginForm({ returnTo, local }: LoginFormProps) {
	const router = useRouter();
	const [username, setUsername] = useState("");
	const [password, setPassword] = useState("");

	const login = useMutation({
		mutationFn: () => authApi.login({ username: username.trim(), password, ...(local ? { local } : {}) }),
		onSuccess: (signedIn) => {
			sessionClient.invalidate();
			const search = `?return_to=${encodeURIComponent(returnTo)}`;
			if (signedIn.mfa_required) {
				router.history.push(`${MFA_CHALLENGE_PATH}${search}`);
			} else if (signedIn.mfa_enrollment_required) {
				router.history.push(`${MFA_ENROLL_PATH}${search}`);
			} else {
				router.history.push(returnTo);
			}
		},
		onError: () => setPassword(""),
	});

	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (!login.isPending) {
			login.mutate();
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			{login.isError ? (
				<p role="alert" className={classes.alert}>
					{loginErrorMessage(login.error)}
				</p>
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
			<PasswordField label="Password" name="password" autoComplete="current-password" required value={password} onValueChange={setPassword} />
			<Button type="submit" variant="filled" pending={login.isPending} disabled={username.trim() === "" || password === ""}>
				Sign in
			</Button>
		</form>
	);
}
