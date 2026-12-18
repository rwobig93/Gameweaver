import * as RadixDialog from "@radix-ui/react-dialog";
import type { ReactNode } from "react";
import { MdClose } from "react-icons/md";
import { IconButton } from "./Button";
import classes from "./Dialog.module.css";

export interface DialogProps {
	open?: boolean;
	defaultOpen?: boolean;
	onOpenChange?: (open: boolean) => void;
	/** Element that opens the dialog; focus returns to it on close. */
	trigger?: ReactNode;
	title: string;
	description?: ReactNode;
	children?: ReactNode;
	/** Action row; use `DialogClose` for buttons that dismiss the dialog. */
	footer?: ReactNode;
}

export function Dialog({ open, defaultOpen, onOpenChange, trigger, title, description, children, footer }: DialogProps) {
	return (
		<RadixDialog.Root open={open} defaultOpen={defaultOpen} onOpenChange={onOpenChange}>
			{trigger ? <RadixDialog.Trigger asChild>{trigger}</RadixDialog.Trigger> : null}
			<RadixDialog.Portal>
				<RadixDialog.Overlay className={classes.overlay} />
				<RadixDialog.Content className={classes.content}>
					<header className={classes.header}>
						<RadixDialog.Title className={classes.title}>{title}</RadixDialog.Title>
						<RadixDialog.Close asChild>
							<IconButton label="Close" intent="secondary">
								<MdClose />
							</IconButton>
						</RadixDialog.Close>
					</header>
					{description ? <RadixDialog.Description className={classes.description}>{description}</RadixDialog.Description> : null}
					{children ? <div className={classes.body}>{children}</div> : null}
					{footer ? <footer className={classes.footer}>{footer}</footer> : null}
				</RadixDialog.Content>
			</RadixDialog.Portal>
		</RadixDialog.Root>
	);
}

export const DialogClose = RadixDialog.Close;
