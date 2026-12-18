import { useMutation } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Button, PasswordField, ProgressBar, TextField } from "@/components/ui";
import { sessionClient } from "@/features/shell";
import classes from "./AuthPage.module.css";
import { authApi, setupErrorMessage } from "./api";
import { passwordStrength } from "./passwordStrength";
import type { SetupStepProps } from "./SetupSteps";

/** Creates the first admin with the setup token and signs them in. */
export function SetupAccountStep({ onDone }: SetupStepProps) {
	const [token, setToken] = useState("");
	const [username, setUsername] = useState("");
	const [email, setEmail] = useState("");
	const [password, setPassword] = useState("");
	const strength = passwordStrength(password);

	const create = useMutation({
		mutationFn: () => authApi.completeSetup({ token: token.trim(), username: username.trim(), email: email.trim(), password }),
		onSuccess: () => {
			sessionClient.invalidate();
			onDone();
		},
	});

	const ready = token.trim() !== "" && username.trim() !== "" && email.trim() !== "" && strength.acceptable;

	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (ready && !create.isPending) {
			create.mutate();
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			{create.isError ? (
				<p role="alert" className={classes.alert}>
					{setupErrorMessage(create.error)}
				</p>
			) : null}
			<PasswordField
				label="Setup token"
				name="setup-token"
				autoComplete="off"
				required
				hint="Read it from the setup-token file in the server data directory."
				value={token}
				onValueChange={setToken}
			/>
			<TextField
				label="Admin username"
				name="username"
				autoComplete="username"
				autoCapitalize="off"
				spellCheck={false}
				required
				value={username}
				onChange={(event) => setUsername(event.target.value)}
			/>
			<TextField label="Email" name="email" type="email" autoComplete="email" required value={email} onChange={(event) => setEmail(event.target.value)} />
			<div className={classes.strength}>
				<PasswordField label="Password" name="password" allowGenerate required value={password} onValueChange={setPassword} />
				<ProgressBar label="Password strength" value={strength.percent} />
				<p className={classes.muted} aria-live="polite">
					{strength.label}
				</p>
			</div>
			<Button type="submit" variant="filled" pending={create.isPending} disabled={!ready}>
				Create admin account
			</Button>
		</form>
	);
}
