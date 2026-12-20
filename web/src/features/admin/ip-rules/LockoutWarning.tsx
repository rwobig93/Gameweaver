import classes from "../Admin.module.css";

export interface LockoutWarningProps {
	/** The server's explanation, which names the blocked address. */
	message: string;
}

/** Shown when a change would block the signed-in admin's own address, before it is confirmed. */
export function LockoutWarning({ message }: LockoutWarningProps) {
	return (
		<div role="alert" className={classes.section}>
			<strong>This change would lock you out</strong>
			<p className={classes.alert}>{message}</p>
			<p className={classes.hint}>
				Your browser loses access as soon as it applies. To recover, run <code>gw-server ip-rules allow &lt;your address&gt;</code> or{" "}
				<code>gw-server ip-rules clear</code> on the server host, or open the web UI from the server host itself.
			</p>
		</div>
	);
}
