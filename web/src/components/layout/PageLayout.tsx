import type { ComponentPropsWithRef } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./PageLayout.module.css";

export interface PageLayoutProps extends ComponentPropsWithRef<"div"> {
	/** `wide` for lists and dashboards, `form` for settings, editors and wizards. */
	width?: "wide" | "form";
}

/** The centered content column of a page, with the spacing between its blocks. */
export function PageLayout({ width = "wide", className, ...rest }: PageLayoutProps) {
	return <div {...rest} className={cx(classes.page, classes[width], className)} />;
}
