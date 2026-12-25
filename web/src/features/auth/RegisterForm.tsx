import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Alert, Button, Text, TextField } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import classes from "./AuthPage.module.css";
import { accountErrorMessage, authApi } from "./api";
import { PasswordStrengthField } from "./PasswordStrengthField";
import { passwordStrength } from "./passwordStrength";

/** Same answer whether or not the name or address was already taken. */
export const REGISTER_CONFIRMATION =
	"If the details can be used, an email with a link to confirm your address is on its way. Your account is ready after you open it.";

/** Self-registration; `closed` is what the providers listing says, and a 404 on submit stays the fallback. */
export function RegisterForm({ closed = false }: { closed?: boolean }) {
	const [username, setUsername] = useState("");
	const [email, setEmail] = useState("");
	const [password, setPassword] = useState("");
	const register = useMutation({
		mutationFn: () => authApi.register({ username: username.trim(), email: email.trim(), password }),
		onError: () => undefined,
	});

	if (register.isSuccess) {
		return (
			<>
				<Alert tone="success">{REGISTER_CONFIRMATION}</Alert>
				<p className={classes.footer}>
					<Link to="/login">Back to sign in</Link>
				</p>
			</>
		);
	}

	if (closed || (register.error instanceof ApiError && register.error.status === 404)) {
		return (
			<>
				<Alert tone="error">Registration is not open on this server.</Alert>
				<p className={classes.footer}>
					<Link to="/login">Back to sign in</Link>
				</p>
			</>
		);
	}

	const ready = username.trim() !== "" && email.trim() !== "" && passwordStrength(password).acceptable;
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (ready && !register.isPending) {
			register.mutate();
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			{register.isError ? <Alert tone="error">{accountErrorMessage(register.error)}</Alert> : null}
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
			<TextField label="Email" name="email" type="email" autoComplete="email" required value={email} onChange={(event) => setEmail(event.target.value)} />
			<PasswordStrengthField value={password} onValueChange={setPassword} />
			<Button type="submit" variant="filled" pending={register.isPending} disabled={!ready}>
				Create account
			</Button>
			<Text tone="muted" size="sm" className={classes.footer}>
				Already have an account? <Link to="/login">Sign in</Link>
			</Text>
		</form>
	);
}
