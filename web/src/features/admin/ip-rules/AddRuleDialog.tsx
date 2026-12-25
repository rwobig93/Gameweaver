import { useMutation } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Alert, Button, Dialog, Select, TextField } from "@/components/ui";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { type IpRuleAction, type IpRuleListing, ipRulesApi, isLockout, type NewIpRule } from "./api";
import { LockoutWarning } from "./LockoutWarning";
import { EXPIRY_OPTIONS } from "./rules";

export interface AddRuleDialogProps {
	listing: IpRuleListing;
	onSaved: () => void;
}

const ACTION_OPTIONS = [
	{ value: "deny", label: "Deny" },
	{ value: "allow", label: "Allow" },
];

/** Adds a manual rule. A rule that would block the admin's own address needs a second, explicit confirmation. */
export function AddRuleDialog({ listing, onSaved }: AddRuleDialogProps) {
	const [open, setOpen] = useState(false);
	const [cidr, setCidr] = useState("");
	const [action, setAction] = useState<IpRuleAction>("deny");
	const [reason, setReason] = useState("");
	const [expiry, setExpiry] = useState("never");
	const save = useMutation({
		mutationFn: (rule: NewIpRule) => ipRulesApi.create(rule),
		onSuccess: () => {
			setOpen(false);
			onSaved();
		},
	});
	const lockout = isLockout(save.error) ? save.error : null;

	const rule = (confirmLockout: boolean): NewIpRule => ({
		cidr: cidr.trim(),
		action,
		reason: reason.trim(),
		expires_in_secs: EXPIRY_OPTIONS.find((option) => option.value === expiry)?.seconds ?? null,
		confirm_lockout: confirmLockout,
	});
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		save.mutate(rule(false));
	};
	const startsAllowlist = action === "allow" && !listing.allowlist_mode;

	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				setOpen(next);
				if (next) {
					setCidr("");
					setAction("deny");
					setReason("");
					setExpiry("never");
					save.reset();
				}
			}}
			trigger={<Button variant="filled">Add rule</Button>}
			title="Add IP rule"
			description="An IPv4 or IPv6 address, or a CIDR range such as 192.0.2.0/24."
		>
			<form onSubmit={submit} className={classes.form}>
				<TextField
					label="Address or range"
					value={cidr}
					onChange={(event) => {
						setCidr(event.target.value);
						save.reset();
					}}
					autoComplete="off"
					spellCheck={false}
				/>
				<Select
					label="Action"
					showLabel
					options={ACTION_OPTIONS}
					value={action}
					onValueChange={(value) => {
						setAction(value as IpRuleAction);
						save.reset();
					}}
				/>
				<TextField label="Reason" value={reason} maxLength={256} onChange={(event) => setReason(event.target.value)} />
				<Select
					label="Expires"
					showLabel
					options={EXPIRY_OPTIONS.map(({ value, label }) => ({ value, label }))}
					value={expiry}
					onValueChange={setExpiry}
				/>
				{startsAllowlist ? (
					<Alert tone="warning" role="note">
						This turns on allowlist mode: only addresses with an allow rule can reach Gameweaver. Your address is {listing.your_ip}.
					</Alert>
				) : null}
				{lockout ? <LockoutWarning message={lockout.message} /> : <ActionError error={save.error} />}
				<div className={classes.between}>
					{lockout ? (
						<Button type="button" intent="error" variant="filled" pending={save.isPending} onClick={() => save.mutate(rule(true))}>
							Add anyway and lose access
						</Button>
					) : (
						<Button type="submit" variant="filled" pending={save.isPending} disabled={cidr.trim() === ""}>
							Add rule
						</Button>
					)}
				</div>
			</form>
		</Dialog>
	);
}
