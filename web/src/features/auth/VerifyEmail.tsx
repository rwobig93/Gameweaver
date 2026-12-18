import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { Spinner } from "@/components/ui";
import classes from "./AuthPage.module.css";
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
		return (
			<p role="alert" className={classes.alert}>
				This link is incomplete. Open the link from the email again.
			</p>
		);
	}
	if (verify.isSuccess) {
		return (
			<>
				<p role="status">Your email address is confirmed.</p>
				<p>
					<Link to="/">Continue</Link>
				</p>
			</>
		);
	}
	if (verify.isError) {
		return (
			<>
				<p role="alert" className={classes.alert}>
					{accountErrorMessage(verify.error)}
				</p>
				<p className={classes.muted}>
					A confirmation link works once and for a limited time. Ask an administrator or request the email again if it no longer works.
				</p>
			</>
		);
	}
	return (
		<p className={classes.muted} role="status">
			<Spinner /> Confirming your email address
		</p>
	);
}
