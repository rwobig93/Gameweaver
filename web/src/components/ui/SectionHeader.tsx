import type { ReactNode } from "react";
import classes from "./SectionHeader.module.css";

export interface SectionHeaderProps {
	title: string;
	level?: 2 | 3 | 4;
	tone?: "primary" | "secondary" | "tertiary";
	actions?: ReactNode;
}

export function SectionHeader({ title, level = 2, tone = "primary", actions }: SectionHeaderProps) {
	const Heading = `h${level}` as const;
	return (
		<div className={`${classes.header} section-header-${tone}`}>
			<Heading className={classes.title}>{title}</Heading>
			{actions ? <div className={classes.actions}>{actions}</div> : null}
		</div>
	);
}
