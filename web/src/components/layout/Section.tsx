import { type ComponentPropsWithRef, type ReactNode, type Ref, useId } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./Section.module.css";

/** Heading level of a section title. */
export type SectionLevel = 2 | 3 | 4;
/** Accent rule on top of a section. */
export type SectionTone = "primary" | "secondary" | "tertiary" | "error";

export interface SectionProps extends Omit<ComponentPropsWithRef<"section">, "title"> {
	/** Also names the region. */
	title: string;
	/** Heading level; 2 directly under the page title, 3 for a section inside a section. */
	level?: SectionLevel | undefined;
	/** A 3px accent rule on top; `error` marks a danger section. */
	tone?: SectionTone | undefined;
	/** Buttons at the end of the header. */
	actions?: ReactNode;
	/** Removes the body padding so a table or list meets the section edges. */
	flush?: boolean;
	/** Action row under the content, for example Save and Discard. */
	footer?: ReactNode;
	headingRef?: Ref<HTMLHeadingElement>;
}

/** An opaque surface with its title centered in a header and the content inside it. */
export function Section({ title, level = 2, tone, actions, flush = false, footer, headingRef, className, children, ...rest }: SectionProps) {
	const headingId = useId();
	const Heading = `h${level}` as const;
	return (
		<section aria-labelledby={headingId} {...rest} className={cx(classes.section, tone ? classes[tone] : undefined, className)}>
			<div className={classes.head}>
				<Heading id={headingId} ref={headingRef} tabIndex={headingRef ? -1 : undefined} className={classes.title}>
					{title}
				</Heading>
				{actions ? <div className={classes.actions}>{actions}</div> : null}
			</div>
			<div className={cx(classes.body, flush ? classes.flush : undefined)}>{children}</div>
			{footer ? <div className={classes.footer}>{footer}</div> : null}
		</section>
	);
}
