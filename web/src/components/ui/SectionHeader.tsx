import type { ReactNode, Ref } from "react";
import { cx } from "./cx";
import classes from "./SectionHeader.module.css";

export type SectionLevel = 2 | 3 | 4;
export type SectionTone = "primary" | "secondary" | "tertiary" | "error";

export interface SectionHeadProps {
	title: string;
	level: SectionLevel;
	actions?: ReactNode | undefined;
	headingId?: string | undefined;
	/** Lets a flow move focus to the title, for example after a wizard step change. */
	headingRef?: Ref<HTMLHeadingElement> | undefined;
	className?: string | undefined;
}

/** The title row of a section: the title stays centred whatever the actions at the end take up. */
export function SectionHead({ title, level, actions, headingId, headingRef, className }: SectionHeadProps) {
	const Heading = `h${level}` as const;
	return (
		<div className={cx(classes.header, className)}>
			<Heading id={headingId} ref={headingRef} tabIndex={headingRef ? -1 : undefined} className={classes.title}>
				{title}
			</Heading>
			{actions ? <div className={classes.actions}>{actions}</div> : null}
		</div>
	);
}

export interface SectionHeaderProps {
	title: string;
	level?: SectionLevel;
	tone?: Exclude<SectionTone, "error">;
	actions?: ReactNode;
}

/** A section title on its own surface; new pages use `Section`, which holds the content too. */
export function SectionHeader({ title, level = 2, tone = "primary", actions }: SectionHeaderProps) {
	return (
		<div className={cx(classes.standalone, classes[tone])}>
			<SectionHead title={title} level={level} actions={actions} />
		</div>
	);
}
