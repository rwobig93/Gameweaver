import { CopyButton } from "@/components/ui";
import classes from "./Hosts.module.css";

export interface InstallCommandProps {
	/** Names the command for readers and for the copy button. */
	label: string;
	command: string;
}

/** A command to run on the host with a button that copies it. */
export function InstallCommand({ label, command }: InstallCommandProps) {
	return (
		<div>
			<p className={classes.muted}>{label}</p>
			<div className={classes.codeRow}>
				<code className={classes.code}>{command}</code>
				<CopyButton text={command} label={`Copy ${label.toLowerCase()}`} />
			</div>
		</div>
	);
}
