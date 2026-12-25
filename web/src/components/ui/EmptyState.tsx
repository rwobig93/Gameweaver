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
	/** Heading level; 3 inside a `Section`. */
	level?: 2 | 3 | 4;
}

export function EmptyState({ title, description, action, docsHref, docsLabel = "Read the documentation", icon, level = 2 }: EmptyStateProps) {
	const Heading = `h${level}` as const;
	return (
		<section className={classes.empty} aria-label={title}>
			{icon ? (
				<span className={classes.icon} aria-hidden="true">
					{icon}
				</span>
			) : null}
			<Heading className={classes.title}>{title}</Heading>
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
