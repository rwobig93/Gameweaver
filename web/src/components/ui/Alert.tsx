import type { ComponentPropsWithRef, ReactNode } from "react";
import { MdCheckCircle, MdClose, MdError, MdInfo, MdWarning } from "react-icons/md";
import classes from "./Alert.module.css";
import { IconButton } from "./Button";
import { cx } from "./cx";

export type AlertTone = "info" | "success" | "warning" | "error";

const ICONS = { info: MdInfo, success: MdCheckCircle, warning: MdWarning, error: MdError };

export interface AlertProps extends Omit<ComponentPropsWithRef<"div">, "title"> {
	tone?: AlertTone;
	title?: ReactNode;
	/** Buttons or a link that resolve what the message says. */
	action?: ReactNode;
	/** Adds a dismiss button. */
	onDismiss?: () => void;
	dismissLabel?: string;
}

/** A message inside a page. Errors are announced at once, other tones politely; pass `role="note"` for fixed text. */
export function Alert({ tone = "info", title, action, onDismiss, dismissLabel = "Dismiss", role, className, children, ...rest }: AlertProps) {
	const Icon = ICONS[tone];
	return (
		<div {...rest} role={role ?? (tone === "error" ? "alert" : "status")} className={cx(classes.alert, classes[tone], className)}>
			<Icon aria-hidden="true" className={classes.icon} />
			<div className={classes.content}>
				{title ? <p className={classes.title}>{title}</p> : null}
				{children ? <div className={classes.body}>{children}</div> : null}
			</div>
			{action ? <div className={classes.action}>{action}</div> : null}
			{onDismiss ? (
				<IconButton label={dismissLabel} intent="neutral" onClick={onDismiss}>
					<MdClose />
				</IconButton>
			) : null}
		</div>
	);
}
