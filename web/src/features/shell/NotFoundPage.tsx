import { Link } from "@tanstack/react-router";
import classes from "./Shell.module.css";

export function NotFoundPage() {
	return (
		<div className={classes.page}>
			<h1 className={classes.pageHeading}>Page not found</h1>
			<p>There is nothing at this address.</p>
			<p>
				<Link to="/">Back to the dashboard</Link>
			</p>
		</div>
	);
}
