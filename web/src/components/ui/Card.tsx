import type { ComponentPropsWithRef } from "react";
import classes from "./Card.module.css";
import { cx } from "./cx";

export interface CardProps extends ComponentPropsWithRef<"div"> {
	/** Adds the hover state used for clickable cards. */
	interactive?: boolean;
}

/** An opaque surface without a title; use `Section` when the block has a heading. */
export function Card({ interactive = false, className, ...rest }: CardProps) {
	return <div {...rest} className={cx(classes.card, interactive ? classes.interactive : undefined, className)} />;
}
