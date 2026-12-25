import { type FormEvent, useEffect, useRef, useState } from "react";
import { Button, TextField } from "@/components/ui";
import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";
import classes from "./MfaStepUpDialog.module.css";

export interface MfaCodeFormProps {
	/** Called once the server accepted the code; the response says whether enrollment is still outstanding. */
	onVerified: (signedIn: components["schemas"]["SignedIn"]) => void;
	submitLabel?: string;
	/** Move focus into the code field when the form appears. */
	focusOnMount?: boolean;
	/** Full-width buttons stacked under the field, as on the sign-in pages. */
	stretch?: boolean;
}

/** Authenticator or recovery code entry that posts to `POST /api/v1/auth/mfa`; used by the sign-in challenge and the step-up prompt. */
export function MfaCodeForm({ onVerified, submitLabel = "Confirm", focusOnMount = false, stretch = false }: MfaCodeFormProps) {
	const [code, setCode] = useState("");
	const [useRecovery, setUseRecovery] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [pending, setPending] = useState(false);
	const input = useRef<HTMLInputElement>(null);

	useEffect(() => {
		if (focusOnMount) {
			input.current?.focus();
		}
	}, [focusOnMount]);

	const submit = async (event: FormEvent): Promise<void> => {
		event.preventDefault();
		if (pending || code.trim() === "") {
			return;
		}
		setPending(true);
		setError(null);
		try {
			const signedIn = unwrap(await api.POST("/api/v1/auth/mfa", { body: useRecovery ? { recovery_code: code.trim() } : { code: code.trim() } }));
			onVerified(signedIn);
		} catch (failure) {
			setError(failure instanceof ApiError ? failure.message : "Could not reach the server");
			setCode("");
		} finally {
			setPending(false);
		}
	};

	return (
		<form className={classes.form} onSubmit={submit} noValidate>
			<TextField
				ref={input}
				label={useRecovery ? "Recovery code" : "Authenticator code"}
				name="one-time-code"
				value={code}
				onChange={(event) => setCode(event.target.value)}
				autoComplete="one-time-code"
				inputMode={useRecovery ? "text" : "numeric"}
				autoCapitalize="off"
				spellCheck={false}
				error={error}
				required
			/>
			<div className={stretch ? classes.stretch : classes.actions}>
				<Button type="submit" intent="primary" variant="filled" pending={pending} disabled={code.trim() === ""}>
					{submitLabel}
				</Button>
				<Button
					type="button"
					variant="text"
					intent="neutral"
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
