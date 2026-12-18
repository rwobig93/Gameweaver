import { type ReactNode, useState } from "react";
import { AlertDialog } from "./AlertDialog";
import { TextField } from "./TextField";

export interface ConfirmDestructiveProps {
	open?: boolean;
	onOpenChange?: (open: boolean) => void;
	trigger?: ReactNode;
	/** Name of the thing being destroyed; shown in the title and typed to confirm. */
	targetName: string;
	/** What the action does and what is lost. */
	consequences: ReactNode;
	/** Verb for the danger button, for example "Delete" or "Uninstall". */
	verb: string;
	/** Require the user to type `targetName` before the danger button enables. */
	requireTyping?: boolean;
	/** Resolve to close the dialog; reject to keep it open (report the error in the handler). */
	onConfirm: () => void | Promise<void>;
}

export function ConfirmDestructive({ open, onOpenChange, trigger, targetName, consequences, verb, requireTyping = false, onConfirm }: ConfirmDestructiveProps) {
	const [typed, setTyped] = useState("");
	const [pending, setPending] = useState(false);
	const [innerOpen, setInnerOpen] = useState(false);
	const isOpen = open ?? innerOpen;

	const setOpen = (next: boolean) => {
		if (!next) {
			setTyped("");
		}
		setInnerOpen(next);
		onOpenChange?.(next);
	};

	const confirm = async () => {
		setPending(true);
		try {
			await onConfirm();
			setOpen(false);
		} catch {
			// The handler reports its own failure; the dialog stays open for a retry
		} finally {
			setPending(false);
		}
	};

	return (
		<AlertDialog
			open={isOpen}
			onOpenChange={setOpen}
			trigger={trigger}
			title={`${verb} ${targetName}?`}
			description={consequences}
			actionLabel={verb}
			actionIntent="error"
			actionDisabled={requireTyping && typed !== targetName}
			actionPending={pending}
			onAction={confirm}
		>
			{requireTyping ? (
				<TextField
					label={`Type ${targetName} to confirm`}
					hint="This cannot be undone."
					value={typed}
					onChange={(event) => setTyped(event.target.value)}
					autoComplete="off"
					spellCheck={false}
				/>
			) : null}
		</AlertDialog>
	);
}
