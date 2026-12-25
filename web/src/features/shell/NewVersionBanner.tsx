import { useSyncExternalStore } from "react";
import { Alert, Button } from "@/components/ui";
import { buildWatcher } from "@/lib/api/client";
import classes from "./NewVersionBanner.module.css";

/** Offered when the server runs another build than this tab; the reload is the user's choice so unsaved forms survive. */
export function NewVersionBanner() {
	const stale = useSyncExternalStore(buildWatcher.store.subscribe, buildWatcher.store.getSnapshot);
	if (!stale) {
		return null;
	}
	return (
		<div className={classes.frame}>
			<Alert action={<Button onClick={() => window.location.reload()}>Reload</Button>}>A new version is available - reload</Alert>
		</div>
	);
}
