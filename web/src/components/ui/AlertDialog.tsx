import * as RadixAlertDialog from "@radix-ui/react-alert-dialog";
import type { ReactNode } from "react";
import { Button, type ButtonIntent } from "./Button";
import classes from "./Dialog.module.css";

export interface AlertDialogProps {
	open?: boolean;
	onOpenChange?: (open: boolean) => void;
	trigger?: ReactNode;
	title: string;
	description: ReactNode;
	children?: ReactNode;
	cancelLabel?: string;
	/** Verb-led label for the confirming button. */
	actionLabel: string;
	actionIntent?: ButtonIntent;
	actionDisabled?: boolean;
	actionPending?: boolean;
	/** Runs when the action is chosen; the dialog stays open until the caller closes it. */
	onAction: () => void;
}

/** Modal that interrupts the user; focus starts on Cancel and Esc dismisses it. */
export function AlertDialog({
	open,
	onOpenChange,
	trigger,
	title,
	description,
	children,
	cancelLabel = "Cancel",
	actionLabel,
	actionIntent = "primary",
	actionDisabled,
	actionPending,
	onAction,
}: AlertDialogProps) {
	return (
		<RadixAlertDialog.Root open={open} onOpenChange={onOpenChange}>
			{trigger ? <RadixAlertDialog.Trigger asChild>{trigger}</RadixAlertDialog.Trigger> : null}
			<RadixAlertDialog.Portal>
				<RadixAlertDialog.Overlay className={classes.overlay} />
				<RadixAlertDialog.Content className={classes.content}>
					<RadixAlertDialog.Title className={classes.title}>{title}</RadixAlertDialog.Title>
					<RadixAlertDialog.Description className={classes.description}>{description}</RadixAlertDialog.Description>
					{children ? <div className={classes.body}>{children}</div> : null}
					<footer className={classes.footer}>
						<RadixAlertDialog.Cancel asChild>
							<Button intent="secondary" disabled={actionPending}>
								{cancelLabel}
							</Button>
						</RadixAlertDialog.Cancel>
						<Button intent={actionIntent} variant="filled" disabled={actionDisabled} pending={actionPending} onClick={onAction}>
							{actionLabel}
						</Button>
					</footer>
				</RadixAlertDialog.Content>
			</RadixAlertDialog.Portal>
		</RadixAlertDialog.Root>
	);
}
