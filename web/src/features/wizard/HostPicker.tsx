import { Badge } from "@/components/ui";
import type { HostOption } from "./api";
import classes from "./Wizard.module.css";

export const REASON_TEXT: Record<string, string> = {
	no_permission: "You may not create servers on this host",
	disabled: "The host is disabled",
	os_unsupported: "The game does not run on this host's operating system",
	os_unknown: "The host has not reported its operating system yet",
	offline: "The host is offline",
	no_free_ports: "The host has no free ports for this game",
};

export interface HostPickerProps {
	hosts: readonly HostOption[];
	value: string;
	onValueChange: (id: string) => void;
	error?: string | undefined;
	errorId: string;
}

/** Host choice: hosts that cannot take the game stay visible, disabled, with the reason. */
export function HostPicker({ hosts, value, onValueChange, error, errorId }: HostPickerProps) {
	return (
		<div
			role="radiogroup"
			aria-label="Host"
			aria-invalid={error ? true : undefined}
			aria-describedby={error ? errorId : undefined}
			tabIndex={-1}
			className={classes.choices}
		>
			{hosts.map((host) => {
				const reasonId = `host-${host.id}-reason`;
				return (
					<label key={host.id} className={classes.choice} data-disabled={host.eligible ? undefined : "true"}>
						<input
							type="radio"
							name="host"
							value={host.id}
							checked={value === host.id}
							disabled={!host.eligible}
							aria-describedby={host.reason ? reasonId : undefined}
							onChange={() => onValueChange(host.id)}
						/>
						<span className={classes.choiceBody}>
							<span className={classes.choiceTitle}>{host.name}</span>
							<span className={classes.choiceMeta}>
								<Badge tone={host.status === "online" ? "success" : "neutral"}>{host.status}</Badge>
								{host.os ? <Badge>{host.os === "windows" ? "Windows" : "Linux"}</Badge> : null}
							</span>
							{host.reason ? (
								<span id={reasonId} className={classes.reason}>
									{REASON_TEXT[host.reason] ?? "This host cannot take the game"}
								</span>
							) : null}
						</span>
					</label>
				);
			})}
		</div>
	);
}
