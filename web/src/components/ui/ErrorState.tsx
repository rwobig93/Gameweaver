import { MdError, MdRefresh } from "react-icons/md";
import { Button } from "./Button";
import { CopyButton } from "./CopyButton";
import classes from "./ErrorState.module.css";

export interface ErrorStateProps {
	message: string;
	/** Server request id, quoted when reporting the problem. */
	requestId?: string;
	onRetry?: () => void;
	retryPending?: boolean;
}

export function ErrorState({ message, requestId, onRetry, retryPending }: ErrorStateProps) {
	const diagnostics = [`Error: ${message}`, requestId ? `Request id: ${requestId}` : null, `Time: ${new Date().toISOString()}`].filter(Boolean).join("\n");

	return (
		<div className={classes.error} role="alert">
			<MdError aria-hidden="true" className={classes.icon} />
			<p className={classes.message}>{message}</p>
			{requestId ? <p className={classes.meta}>Request id: {requestId}</p> : null}
			<div className={classes.actions}>
				{onRetry ? (
					<Button intent="primary" startIcon={<MdRefresh aria-hidden="true" />} pending={retryPending} onClick={onRetry}>
						Retry
					</Button>
				) : null}
				<span className={classes.copy}>
					<CopyButton text={diagnostics} label="Copy diagnostics" />
				</span>
			</div>
		</div>
	);
}
