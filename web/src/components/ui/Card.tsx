import type { ComponentPropsWithRef } from "react";
import classes from "./Card.module.css";
import { cx } from "./cx";

export interface CardProps extends ComponentPropsWithRef<"div"> {
	/** Adds the hover lift used for clickable cards. */
	interactive?: boolean;
}

export function Card({ interactive = false, className, ...rest }: CardProps) {
	return <div {...rest} className={cx(classes.card, interactive ? "game-card-lift" : undefined, className)} />;
}
