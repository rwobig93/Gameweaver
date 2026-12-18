import type { ReactNode } from "react";
import classes from "./Badge.module.css";
import { cx } from "./cx";

export type BadgeTone = "neutral" | "primary" | "success" | "warning" | "error" | "info";

export interface BadgeProps {
	tone?: BadgeTone;
	icon?: ReactNode;
	className?: string;
	children: ReactNode;
}

/** Generic label chip; use `StatusBadge` for server and host states. */
export function Badge({ tone = "neutral", icon, className, children }: BadgeProps) {
	return (
		<span className={cx(classes.badge, classes[tone], className)}>
			{icon ? (
				<span className={classes.icon} aria-hidden="true">
					{icon}
				</span>
			) : null}
			{children}
		</span>
	);
}
