import type { ReactNode } from "react";
import classes from "./EmptyState.module.css";

export interface EmptyStateProps {
	title: string;
	description: ReactNode;
	/** Primary call to action. */
	action?: ReactNode;
	docsHref?: string;
	docsLabel?: string;
	icon?: ReactNode;
}

export function EmptyState({ title, description, action, docsHref, docsLabel = "Read the documentation", icon }: EmptyStateProps) {
	return (
		<section className={classes.empty} aria-label={title}>
			{icon ? (
				<span className={classes.icon} aria-hidden="true">
					{icon}
				</span>
			) : null}
			<h2 className={classes.title}>{title}</h2>
			<p className={classes.description}>{description}</p>
			{action}
			{docsHref ? (
				<a href={docsHref} className={classes.docs}>
					{docsLabel}
				</a>
			) : null}
		</section>
	);
}
