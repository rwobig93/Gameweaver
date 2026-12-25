import type { ComponentPropsWithRef } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./Stack.module.css";

export interface StackProps extends ComponentPropsWithRef<"div"> {
	/** `column` stacks blocks; `row` lines up controls and wraps them. */
	direction?: "column" | "row";
	/** 8px for related controls, 16px inside a surface, 24px between surfaces. */
	gap?: "sm" | "md" | "lg";
}

/** Vertical or wrapping horizontal spacing, in place of per-feature `.stack` and `.row` classes. */
export function Stack({ direction = "column", gap = "md", className, ...rest }: StackProps) {
	return <div {...rest} className={cx(classes[direction], classes[gap], className)} />;
}
