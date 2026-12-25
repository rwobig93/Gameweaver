import { useMutation } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Section } from "@/components/layout";
import { Alert, Button, PasswordField } from "@/components/ui";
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
		<form onSubmit={submit}>
			<Section
				title="Password"
				footer={
					<Button type="submit" variant="filled" pending={change.isPending} disabled={current === "" || next === ""}>
						Change password
					</Button>
				}
			>
				<div className={classes.fields}>
					<PasswordField label="Current password" name="current-password" required value={current} onValueChange={setCurrent} />
					<PasswordStrengthField label="New password" name="new-password" value={next} onValueChange={setNext} />
				</div>
				{change.isError ? <Alert tone="error">{describeError(change.error).message}</Alert> : null}
				{change.isSuccess ? <Alert tone="success">Password changed. Your other sessions were signed out.</Alert> : null}
			</Section>
		</form>
	);
}
