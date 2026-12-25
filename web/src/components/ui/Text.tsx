import type { ComponentPropsWithRef } from "react";
import { cx } from "./cx";
import classes from "./Text.module.css";

export interface TextProps extends ComponentPropsWithRef<"p"> {
	as?: "p" | "span" | "div";
	/** `muted` for hints and secondary facts; the others state a result in words. */
	tone?: "default" | "muted" | "success" | "warning" | "error";
	size?: "sm" | "md";
	/** For ids, paths and other machine values. */
	mono?: boolean;
}

/** A line of text in one of the text roles, in place of per-feature `.muted`, `.hint` and `.mono` classes. */
export function Text({ as: Element = "p", tone = "default", size = "md", mono = false, className, ...rest }: TextProps) {
	return <Element {...rest} className={cx(classes.text, classes[tone], classes[size], mono ? classes.mono : undefined, className)} />;
}
