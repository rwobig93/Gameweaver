import type { ReactNode } from "react";
import { BrandMark } from "@/components/brand";
import { Card } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import { Main } from "@/features/shell";
import classes from "./AuthPage.module.css";

export interface AuthPageProps {
	heading: string;
	/** `wide` for a long form, such as first-run setup. */
	width?: "narrow" | "wide";
	children: ReactNode;
}

/** Centered card for the pages shown without a session; children render below the heading in order. */
export function AuthPage({ heading, width = "narrow", children }: AuthPageProps) {
	return (
		<Main>
			<div className={classes.page}>
				<Card className={cx(classes.card, width === "wide" ? classes.wide : undefined)}>
					<BrandMark size={32} />
					<h1 className={classes.heading}>{heading}</h1>
					{children}
				</Card>
			</div>
		</Main>
	);
}
