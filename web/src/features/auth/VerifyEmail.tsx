import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { Alert, Button, Spinner, Text } from "@/components/ui";
import { accountErrorMessage, authApi } from "./api";
import { useFragmentToken } from "./useFragmentToken";

/** Confirms an email address or an email change with the token from the emailed link; the token is sent once. */
export function VerifyEmail() {
	const token = useFragmentToken();
	const sent = useRef(false);
	const verify = useMutation({
		mutationFn: (value: string) => authApi.verifyEmail(value),
		onError: () => undefined,
	});
	const { mutate } = verify;

	useEffect(() => {
		if (token !== null && !sent.current) {
			sent.current = true;
			mutate(token);
		}
	}, [token, mutate]);

	if (token === null) {
		return <Alert tone="error">This link is incomplete. Open the link from the email again.</Alert>;
	}
	if (verify.isError) {
		return (
			<>
				<Alert tone="error">{accountErrorMessage(verify.error)}</Alert>
				<Text tone="muted" size="sm">
					A confirmation link works once and for a limited time. Ask an administrator or request the email again if it no longer works.
				</Text>
			</>
		);
	}
	// One status element from start to finish, so the outcome is announced
	const done = verify.isSuccess;
	return (
		<>
			<Alert tone={done ? "success" : "info"}>
				{done ? (
					"Your email address is confirmed."
				) : (
					<>
						<Spinner /> Confirming your email address
					</>
				)}
			</Alert>
			{done ? (
				<Button asChild variant="filled">
					<Link to="/">Continue</Link>
				</Button>
			) : null}
		</>
	);
}
