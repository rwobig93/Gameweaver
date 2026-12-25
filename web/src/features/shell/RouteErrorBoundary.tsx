import { type ErrorComponentProps, useRouter } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { BUILD_ID } from "@/app/buildId";
import { PageLayout } from "@/components/layout";
import { Alert, ErrorState, Spinner } from "@/components/ui";
import { ChunkReloadGuard } from "./chunkReload";
import classes from "./Shell.module.css";

export const chunkReloadGuard = new ChunkReloadGuard(BUILD_ID, window.sessionStorage, () => window.location.reload());

/** Route error component: reloads once when a lazy chunk vanished after an update, otherwise shows a retryable error. */
export function RouteErrorBoundary({ error, reset }: ErrorComponentProps) {
	const router = useRouter();
	const [reloading] = useState(() => ChunkReloadGuard.isChunkError(error) && chunkReloadGuard.canReload());

	useEffect(() => {
		if (reloading) {
			chunkReloadGuard.reload();
		}
	}, [reloading]);

	if (reloading) {
		return (
			<PageLayout width="form" className={classes.standalone}>
				<Alert role="status">
					<Spinner /> Updating to the latest version
				</Alert>
			</PageLayout>
		);
	}

	const message = ChunkReloadGuard.isChunkError(error)
		? "A part of the app could not be loaded. Reload the page to try again."
		: (error instanceof Error && error.message) || "Something went wrong";
	return (
		<PageLayout width="form" className={classes.standalone}>
			<ErrorState
				message={message}
				onRetry={() => {
					reset();
					void router.invalidate();
				}}
			/>
		</PageLayout>
	);
}
