import { type ComponentPropsWithRef, type ReactNode, type Ref, useId } from "react";
import { MdExpandLess, MdExpandMore } from "react-icons/md";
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
	/** Makes the title a button that shows and hides the body and footer. */
	collapse?: SectionCollapse | undefined;
}

export interface SectionCollapse {
	open: boolean;
	/** Left out while the section cannot be closed. */
	onToggle?: (() => void) | undefined;
	/** Id of the badges that describe the button. */
	describedBy?: string | undefined;
}

/** An opaque surface with its title centered in a header and the content inside it. */
export function Section({ title, level = 2, tone, actions, flush = false, footer, headingRef, collapse, className, children, ...rest }: SectionProps) {
	const headingId = useId();
	const bodyId = useId();
	const footerId = useId();
	const closed = collapse ? !collapse.open : false;
	const Heading = `h${level}` as const;
	return (
		<section aria-labelledby={headingId} {...rest} className={cx(classes.section, tone ? classes[tone] : undefined, className)}>
			<div className={cx(classes.head, "border-rainbow")}>
				<Heading id={headingId} ref={headingRef} tabIndex={headingRef ? -1 : undefined} className={classes.title}>
					{collapse ? (
						<button
							type="button"
							className={classes.toggle}
							aria-expanded={collapse.open}
							aria-controls={footer ? `${bodyId} ${footerId}` : bodyId}
							aria-describedby={collapse.describedBy}
							aria-disabled={collapse.onToggle ? undefined : true}
							onClick={collapse.onToggle}
						>
							{collapse.open ? <MdExpandLess aria-hidden="true" /> : <MdExpandMore aria-hidden="true" />}
							<span className="rainbow-text">{title}</span>
						</button>
					) : (
						<span className="rainbow-text">{title}</span>
					)}
				</Heading>
				{actions ? <div className={classes.actions}>{actions}</div> : null}
			</div>
			<div id={bodyId} className={cx(classes.body, flush ? classes.flush : undefined)} hidden={closed}>
				{children}
			</div>
			{footer ? (
				<div id={footerId} className={classes.footer} hidden={closed}>
					{footer}
				</div>
			) : null}
		</section>
	);
}
