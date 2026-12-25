import { type ComponentPropsWithRef, cloneElement, isValidElement, type MouseEvent, type ReactElement, type ReactNode } from "react";
import classes from "./Button.module.css";
import { cx } from "./cx";
import { Spinner } from "./Spinner";

export type ButtonVariant = "outlined" | "filled" | "text";
export type ButtonIntent = "primary" | "secondary" | "tertiary" | "success" | "warning" | "error" | "info" | "neutral";

export interface ButtonProps extends ComponentPropsWithRef<"button"> {
	/** `filled` for the one primary action of a page, `text` for low emphasis actions. */
	variant?: ButtonVariant;
	/** `neutral` for Cancel, Close and other everyday actions; `error` only for destructive ones. */
	intent?: ButtonIntent;
	/** Disables the button and shows a spinner while an action is in flight. */
	pending?: boolean | undefined;
	startIcon?: ReactNode;
	/** Gives the button look to the single child element, for example a router `Link`. */
	asChild?: boolean;
}

interface SlotProps {
	className?: string;
	children?: ReactNode;
	onClick?: (event: MouseEvent<HTMLElement>) => void;
}

export function Button({
	variant = "outlined",
	intent = "primary",
	pending = false,
	startIcon,
	asChild = false,
	className,
	children,
	disabled,
	type = "button",
	onClick,
	...rest
}: ButtonProps) {
	const styles = cx(classes.button, classes[variant], classes[intent], className);
	const off = disabled || pending;
	const icon = pending ? <Spinner /> : startIcon;

	if (asChild && isValidElement(children)) {
		const child = children as ReactElement<SlotProps>;
		return cloneElement(
			child,
			{
				...(rest as object),
				className: cx(styles, child.props.className),
				...{ "aria-disabled": off || undefined, "aria-busy": pending || undefined },
				onClick: (event: MouseEvent<HTMLElement>) => {
					if (off) {
						event.preventDefault();
						return;
					}
					child.props.onClick?.(event);
					onClick?.(event as MouseEvent<HTMLButtonElement>);
				},
			},
			icon,
			child.props.children,
		);
	}

	return (
		<button {...rest} type={type} className={styles} disabled={off} aria-busy={pending || undefined} onClick={onClick}>
			{icon}
			{children}
		</button>
	);
}

export interface IconButtonProps extends Omit<ButtonProps, "startIcon" | "children" | "aria-label" | "asChild" | "variant"> {
	/** Accessible name; icon-only controls have no visible text. */
	label: string;
	children: ReactNode;
}

export function IconButton({ label, children, className, pending, ...rest }: IconButtonProps) {
	return (
		<Button {...rest} pending={pending} aria-label={label} className={cx(classes.icon, className)}>
			{pending ? null : (
				<span aria-hidden="true" className={classes.glyph}>
					{children}
				</span>
			)}
		</Button>
	);
}
