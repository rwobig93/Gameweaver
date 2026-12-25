import { Link } from "@tanstack/react-router";
import { PageHeader, PageLayout } from "@/components/layout";
import { Button } from "@/components/ui";
import classes from "./Shell.module.css";

export function NotFoundPage() {
	return (
		<PageLayout width="form" className={classes.standalone}>
			<PageHeader title="Page not found" description={<p>There is nothing at this address.</p>}>
				<div>
					<Button asChild>
						<Link to="/">Back to the dashboard</Link>
					</Button>
				</div>
			</PageHeader>
		</PageLayout>
	);
}
