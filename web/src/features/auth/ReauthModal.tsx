import { useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useState, useSyncExternalStore } from "react";
import { Button, Dialog, PasswordField, TextField } from "@/components/ui";
import { MfaCodeForm, reauthPrompt, type Session, sessionClient } from "@/features/shell";
import { queryKeys } from "@/lib/api/keys";
import classes from "./AuthPage.module.css";
import { authApi, loginErrorMessage, type SignedIn } from "./api";

/**
 * Signs the user in again in place when the session expired during use. The page underneath stays mounted, so the route and any
 * form drafts survive; when the dialog is confirmed the failed request runs once more, and when it is dismissed the browser goes to the sign-in page.
 */
export function ReauthModal() {
	const open = useSyncExternalStore(reauthPrompt.open.subscribe, reauthPrompt.open.getSnapshot);
	return (
		<Dialog
			open={open}
			onOpenChange={(next) => !next && reauthPrompt.resolve(false)}
			title="Your session expired"
			description="Sign in again to carry on. What you were doing stays as it is."
		>
			{open ? <ReauthForm /> : null}
		</Dialog>
	);
}

function ReauthForm() {
	const queryClient = useQueryClient();
	const [previous] = useState(() => queryClient.getQueryData<Session>(queryKeys.session.all())?.user);
	const [username, setUsername] = useState(previous?.username ?? "");
	const [password, setPassword] = useState("");
	const [error, setError] = useState<string | null>(null);
	const [pending, setPending] = useState(false);
	const [secondFactor, setSecondFactor] = useState(false);

	const finish = async (signedIn: SignedIn): Promise<void> => {
		// A different account must not carry on with someone else's open page and drafts
		if (previous && signedIn.user.id !== previous.id) {
			await sessionClient.logout().catch(() => undefined);
			setSecondFactor(false);
			setError(`That is a different account. Sign in as ${previous.username} to carry on.`);
			return;
		}
		sessionClient.invalidate();
		reauthPrompt.resolve(true);
	};

	const submit = async (event: FormEvent): Promise<void> => {
		event.preventDefault();
		if (pending || username.trim() === "" || password === "") {
			return;
		}
		setPending(true);
		setError(null);
		try {
			const signedIn = await authApi.login({ username: username.trim(), password });
			if (signedIn.mfa_required) {
				setSecondFactor(true);
			} else {
				await finish(signedIn);
			}
		} catch (failure) {
			setError(loginErrorMessage(failure));
			setPassword("");
		} finally {
			setPending(false);
		}
	};

	if (secondFactor) {
		return <MfaCodeForm focusOnMount submitLabel="Verify" onVerified={(signedIn) => void finish(signedIn)} />;
	}

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			{error ? (
				<p role="alert" className={classes.alert}>
					{error}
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
			<Button type="submit" variant="filled" pending={pending} disabled={username.trim() === "" || password === ""}>
				Sign in
			</Button>
		</form>
	);
}
