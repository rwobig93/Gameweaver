import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { type FormEvent, useState } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, Badge, Button, ErrorState, Skeleton, Text, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi } from "./api";

/** Two-factor authentication state with set-up and turn-off. */
export function MfaPanel() {
	const queryClient = useQueryClient();
	const status = useQuery({ queryKey: queryKeys.mfa.status(), queryFn: () => accountApi.mfaStatus(), retry: false });
	const [code, setCode] = useState("");
	const [useRecovery, setUseRecovery] = useState(false);
	const disable = useMutation({
		mutationFn: () => accountApi.disableMfa(useRecovery ? { recovery_code: code.trim() } : { code: code.trim() }),
		onSuccess: async () => {
			setCode("");
			await queryClient.invalidateQueries({ queryKey: queryKeys.mfa.status() });
		},
		onError: () => setCode(""),
	});

	const submit = (event: FormEvent): void => {
		event.preventDefault();
		disable.mutate();
	};

	let body: ReactNode;
	if (status.isPending) {
		body = <Skeleton shape="block" />;
	} else if (status.isError) {
		const error = describeError(status.error);
		body = <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void status.refetch()} />;
	} else if (status.data.enabled) {
		body = (
			<form className={classes.fields} onSubmit={submit}>
				<Text>
					<Badge tone="success">On</Badge> {status.data.recovery_codes_left} recovery codes left.
				</Text>
				<TextField
					label={useRecovery ? "Recovery code" : "Code from the app"}
					autoComplete="one-time-code"
					autoCapitalize="off"
					spellCheck={false}
					required
					value={code}
					onChange={(event) => setCode(event.target.value)}
				/>
				{disable.isError ? <Alert tone="error">{describeError(disable.error).message}</Alert> : null}
				<Stack direction="row" gap="sm">
					<Button type="submit" intent="error" pending={disable.isPending} disabled={code.trim() === ""}>
						Turn off two-factor authentication
					</Button>
					<Button variant="text" intent="neutral" onClick={() => setUseRecovery((value) => !value)}>
						{useRecovery ? "Use a code from the app" : "Use a recovery code"}
					</Button>
				</Stack>
				<Text tone="muted" size="sm">
					Turning it off signs out every other session.
				</Text>
			</form>
		);
	} else {
		body = (
			<Stack direction="row">
				<Badge tone="neutral">Off</Badge>
				<Button asChild>
					<Link to="/account/mfa" search={{ return_to: "/account/security" }}>
						Set up two-factor authentication
					</Link>
				</Button>
			</Stack>
		);
	}

	return (
		<Section title="Two-factor authentication">
			<Text tone="muted">
				Two-factor authentication is optional unless an administrator requires enrollment. Sensitive operations, such as creating API tokens, can ask
				for a fresh code; an administrator controls which ones.
			</Text>
			{body}
		</Section>
	);
}
