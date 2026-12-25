import { useMutation } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, Button, CodeBlock, Dialog, Text, useToast } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import { type ResetLink, type UserSummary, usersApi } from "./api";

export interface ResetPasswordDialogProps {
	user: UserSummary;
	smtpRequired: boolean;
}

/** Resets a password either by emailing the account a link or by showing a one-time link once. */
export function ResetPasswordDialog({ user, smtpRequired }: ResetPasswordDialogProps) {
	const { toast } = useToast();
	const [open, setOpen] = useState(false);
	const [link, setLink] = useState<ResetLink | null>(null);
	const show = useMutation({ mutationFn: () => usersApi.issueResetLink(user.id), onSuccess: setLink });
	const email = useMutation({
		mutationFn: () => usersApi.emailResetLink(user.email ?? ""),
		onSuccess: () => {
			toast({
				title: "Reset email requested",
				description: "If the address can receive mail, a link that works for 30 minutes is on its way.",
				tone: "success",
			});
			setOpen(false);
		},
	});
	const canEmail = user.email !== null && user.email_verified && !smtpRequired && !user.disabled;
	const close = (next: boolean): void => {
		setOpen(next);
		if (!next) {
			setLink(null);
			show.reset();
			email.reset();
		}
	};

	return (
		<Dialog
			open={open}
			onOpenChange={close}
			trigger={<Button intent="neutral">Reset password</Button>}
			title={`Reset the password of ${user.display_name}`}
			description="Showing a link signs the account out everywhere at once. An emailed link signs it out when it is used."
		>
			{link ? (
				<Stack>
					<Alert tone="warning" role="note">
						This link is shown once. Anyone who has it can set the password, so hand it over privately.
					</Alert>
					<div data-testid="reset-link">
						<CodeBlock code={link.url ?? link.token} label="link" />
					</div>
					<Text tone="muted" size="sm">
						{link.url ? "" : "The server has no public URL, so this is the token; the person enters it on the reset page. "}
						Expires {formatDateTime(link.expires_at)}.
					</Text>
				</Stack>
			) : (
				<Stack>
					<Stack direction="row" gap="sm">
						<Button variant="filled" disabled={!canEmail} pending={email.isPending} onClick={() => email.mutate()}>
							Email a reset link
						</Button>
						<Button intent="neutral" pending={show.isPending} onClick={() => show.mutate()}>
							Show a link once
						</Button>
					</Stack>
					{canEmail ? null : (
						<Text tone="muted" size="sm">
							Emailing needs verified email on the server and a confirmed address on the account. Show the link instead.
						</Text>
					)}
					<ActionError error={show.error ?? email.error} />
				</Stack>
			)}
		</Dialog>
	);
}
