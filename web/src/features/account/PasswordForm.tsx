import { useMutation } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Button, PasswordField } from "@/components/ui";
import { PasswordStrengthField } from "@/features/auth/PasswordStrengthField";
import { sessionClient } from "@/features/shell/session";
import { describeError } from "@/lib/api/describeError";
import classes from "./Account.module.css";
import { accountApi } from "./api";

/** Change the password; the current one is required. */
export function PasswordForm() {
	const [current, setCurrent] = useState("");
	const [next, setNext] = useState("");
	const change = useMutation({
		mutationFn: () => accountApi.changePassword(current, next),
		onSuccess: () => {
			setCurrent("");
			setNext("");
			sessionClient.invalidate();
		},
		onError: () => setCurrent(""),
	});

	const submit = (event: FormEvent): void => {
		event.preventDefault();
		change.mutate();
	};

	return (
		<section className={classes.section} aria-label="Password">
			<h2>Password</h2>
			<form className={classes.form} onSubmit={submit}>
				<PasswordField label="Current password" name="current-password" required value={current} onValueChange={setCurrent} />
				<PasswordStrengthField label="New password" name="new-password" value={next} onValueChange={setNext} />
				{change.isError ? (
					<p role="alert" className={classes.error}>
						{describeError(change.error).message}
					</p>
				) : null}
				{change.isSuccess ? <p role="status">Password changed. Your other sessions were signed out.</p> : null}
				<Button type="submit" variant="filled" pending={change.isPending} disabled={current === "" || next === ""}>
					Change password
				</Button>
			</form>
		</section>
	);
}
