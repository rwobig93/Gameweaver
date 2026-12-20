import { useState } from "react";
import { AlertDialog, Button, ConfirmDestructive } from "@/components/ui";
import { ActionError } from "../ActionError";
import { type IpRuleView, ipRulesApi, isLockout } from "./api";
import { LockoutWarning } from "./LockoutWarning";

export interface RemoveRuleButtonProps {
	rule: IpRuleView;
	onRemoved: () => void;
}

/** Removes a rule after a confirmation; a removal that would block the admin's own address asks once more. */
export function RemoveRuleButton({ rule, onRemoved }: RemoveRuleButtonProps) {
	const [lockout, setLockout] = useState<string | null>(null);
	const [error, setError] = useState<unknown>(null);
	const [pending, setPending] = useState(false);
	const label = rule.source === "auto" ? "Unblock" : "Remove";

	const remove = async (): Promise<void> => {
		setError(null);
		try {
			await ipRulesApi.remove(rule.id);
			onRemoved();
		} catch (caught) {
			if (isLockout(caught)) {
				setLockout(caught.message);
				return;
			}
			setError(caught);
			throw caught;
		}
	};

	const removeAnyway = async (): Promise<void> => {
		setPending(true);
		try {
			await ipRulesApi.remove(rule.id, true);
			setLockout(null);
			onRemoved();
		} catch (caught) {
			setError(caught);
		} finally {
			setPending(false);
		}
	};

	return (
		<>
			<ConfirmDestructive
				trigger={
					<Button intent="error" aria-label={`${label} ${rule.cidr}`}>
						{label}
					</Button>
				}
				targetName={rule.cidr}
				verb={label}
				consequences={
					rule.action === "allow"
						? "Addresses in this range lose access while other allow rules remain."
						: "Addresses in this range can reach Gameweaver again."
				}
				onConfirm={remove}
			/>
			<AlertDialog
				open={lockout !== null}
				onOpenChange={(open) => {
					if (!open) {
						setLockout(null);
					}
				}}
				title={`${label} ${rule.cidr} anyway?`}
				description="Without this rule, the remaining rules would block your own address."
				actionLabel={`${label} anyway and lose access`}
				actionIntent="error"
				actionPending={pending}
				onAction={() => void removeAnyway()}
			>
				<LockoutWarning message={lockout ?? ""} />
			</AlertDialog>
			<ActionError error={error} />
		</>
	);
}
