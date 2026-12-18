import * as RadixDialog from "@radix-ui/react-dialog";
import { type ReactNode, useRef } from "react";
import { MdClose } from "react-icons/md";
import { IconButton } from "@/components/ui";
import classes from "./Drawer.module.css";

export interface DrawerProps {
	open: boolean;
	onOpenChange: (open: boolean) => void;
	side: "left" | "right";
	title: string;
	children: ReactNode;
}

/** Modal panel sliding in from an edge: focus is trapped, Esc and the overlay close it, focus returns to the opener. */
export function Drawer({ open, onOpenChange, side, title, children }: DrawerProps) {
	const opener = useRef<HTMLElement | null>(null);
	return (
		<RadixDialog.Root open={open} onOpenChange={onOpenChange}>
			<RadixDialog.Portal>
				<RadixDialog.Overlay className={classes.overlay} />
				<RadixDialog.Content
					className={`${classes.content} ${side === "left" ? classes.left : classes.right}`}
					aria-describedby={undefined}
					onOpenAutoFocus={() => {
						opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
					}}
					onCloseAutoFocus={(event) => {
						event.preventDefault();
						opener.current?.focus();
					}}
				>
					<header className={classes.header}>
						<RadixDialog.Title className={classes.title}>{title}</RadixDialog.Title>
						<RadixDialog.Close asChild>
							<IconButton label={`Close ${title.toLowerCase()}`} intent="secondary">
								<MdClose />
							</IconButton>
						</RadixDialog.Close>
					</header>
					<div className={classes.body}>{children}</div>
				</RadixDialog.Content>
			</RadixDialog.Portal>
		</RadixDialog.Root>
	);
}
