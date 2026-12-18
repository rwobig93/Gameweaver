import type { ReactNode } from "react";
import classes from "./Shell.module.css";
import { MAIN_ID } from "./useRouteFocus";

/** The page landmark that skip link and route focus target. */
export function Main({ children }: { children: ReactNode }) {
	return (
		<main id={MAIN_ID} tabIndex={-1} className={classes.main}>
			{children}
		</main>
	);
}
