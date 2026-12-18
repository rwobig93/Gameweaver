import { type FormEvent, useState, useSyncExternalStore } from "react";
import { Button, Dialog, TextField } from "@/components/ui";
import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import classes from "./MfaStepUpDialog.module.css";
import { stepUpPrompt } from "./stepUp";

/** Asks for a fresh authenticator or recovery code when the server demands a step-up, then confirms the session. */
export function MfaStepUpDialog() {
	const open = useSyncExternalStore(stepUpPrompt.open.subscribe, stepUpPrompt.open.getSnapshot);
	return (
		<Dialog
			open={open}
			onOpenChange={(next) => !next && stepUpPrompt.resolve(false)}
			title="Confirm it is you"
			description="This action needs a fresh second factor."
		>
			{open ? <StepUpForm /> : null}
		</Dialog>
	);
}

function StepUpForm() {
	const [code, setCode] = useState("");
	const [useRecovery, setUseRecovery] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [pending, setPending] = useState(false);

	const submit = async (event: FormEvent): Promise<void> => {
		event.preventDefault();
		setPending(true);
		setError(null);
		try {
			unwrap(await api.POST("/api/v1/auth/mfa", { body: useRecovery ? { recovery_code: code.trim() } : { code: code.trim() } }));
			stepUpPrompt.resolve(true);
		} catch (failure) {
			setError(failure instanceof ApiError ? failure.message : "Could not reach the server");
		} finally {
			setPending(false);
		}
	};

	return (
		<form className={classes.form} onSubmit={submit}>
			<TextField
				label={useRecovery ? "Recovery code" : "Authenticator code"}
				value={code}
				onChange={(event) => setCode(event.target.value)}
				autoComplete="one-time-code"
				inputMode={useRecovery ? "text" : "numeric"}
				error={error}
				required
			/>
			<div className={classes.actions}>
				<Button type="submit" intent="primary" variant="filled" pending={pending}>
					Confirm
				</Button>
				<Button
					type="button"
					onClick={() => {
						setUseRecovery(!useRecovery);
						setCode("");
						setError(null);
					}}
				>
					{useRecovery ? "Use authenticator code" : "Use a recovery code"}
				</Button>
			</div>
		</form>
	);
}
