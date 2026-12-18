import type { ComponentPropsWithRef, ReactNode } from "react";
import classes from "./Button.module.css";
import { cx } from "./cx";
import { Spinner } from "./Spinner";

export type ButtonVariant = "outlined" | "filled";
export type ButtonIntent = "primary" | "secondary" | "tertiary" | "success" | "warning" | "error" | "info";

export interface ButtonProps extends ComponentPropsWithRef<"button"> {
	variant?: ButtonVariant;
	intent?: ButtonIntent;
	/** Disables the button and shows a spinner while an action is in flight. */
	pending?: boolean | undefined;
	startIcon?: ReactNode;
}

export function Button({
	variant = "outlined",
	intent = "primary",
	pending = false,
	startIcon,
	className,
	children,
	disabled,
	type = "button",
	...rest
}: ButtonProps) {
	return (
		<button
			{...rest}
			type={type}
			className={cx(classes.button, classes[variant], classes[intent], className)}
			disabled={disabled || pending}
			aria-busy={pending || undefined}
		>
			{pending ? <Spinner /> : startIcon}
			{children}
		</button>
	);
}

export interface IconButtonProps extends Omit<ButtonProps, "startIcon" | "children" | "aria-label"> {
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
