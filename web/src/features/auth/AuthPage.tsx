import type { ReactNode } from "react";
import { BrandMark } from "@/components/brand";
import { Card } from "@/components/ui";
import { Main } from "@/features/shell";
import classes from "./AuthPage.module.css";

export interface AuthPageProps {
	heading: string;
	children: ReactNode;
}

/** Centred card for the pages shown without a session; children render below the heading in order. */
export function AuthPage({ heading, children }: AuthPageProps) {
	return (
		<Main>
			<div className={classes.page}>
				<Card className={classes.card}>
					<BrandMark size={32} />
					<h1 className={classes.heading}>{heading}</h1>
					{children}
				</Card>
			</div>
		</Main>
	);
}
