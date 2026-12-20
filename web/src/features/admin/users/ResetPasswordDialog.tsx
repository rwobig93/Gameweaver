import { useMutation } from "@tanstack/react-query";
import { useState } from "react";
import { Button, CopyButton, Dialog, useToast } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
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
			trigger={<Button>Reset password</Button>}
			title={`Reset the password of ${user.display_name}`}
			description="Showing a link signs the account out everywhere at once. An emailed link signs it out when it is used."
		>
			{link ? (
				<div className={classes.stack}>
					<p className={classes.warning}>This link is shown once. Anyone who has it can set the password, so hand it over privately.</p>
					<p className={classes.mono} data-testid="reset-link">
						{link.url ?? link.token}
					</p>
					<div className={classes.actions}>
						<CopyButton text={link.url ?? link.token} label="Copy link" />
					</div>
					<p className={classes.hint}>
						{link.url ? "" : "The server has no public URL, so this is the token; the person enters it on the reset page. "}
						Expires {formatDateTime(link.expires_at)}.
					</p>
				</div>
			) : (
				<div className={classes.stack}>
					<div className={classes.actions}>
						<Button variant="filled" disabled={!canEmail} pending={email.isPending} onClick={() => email.mutate()}>
							Email a reset link
						</Button>
						<Button pending={show.isPending} onClick={() => show.mutate()}>
							Show a link once
						</Button>
					</div>
					{canEmail ? null : (
						<p className={classes.hint}>
							Emailing needs verified email on the server and a confirmed address on the account. Show the link instead.
						</p>
					)}
					<ActionError error={show.error ?? email.error} />
				</div>
			)}
		</Dialog>
	);
}
