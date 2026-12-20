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
	server_limit: "The host has reached its limit of servers",
	user_limit: "You have reached the limit of your servers on this host",
	not_enough_ram: "The host does not have enough free memory for this game",
	not_enough_disk: "The host does not have enough free disk space for this game",
	not_enough_cpu: "The host is too busy to take another server",
};

export interface HostPickerProps {
	hosts: readonly HostOption[];
	/** What the currency is called; absent while it is off. */
	currencyName?: string | undefined;
	value: string;
	onValueChange: (id: string) => void;
	error?: string | undefined;
	errorId: string;
}

/** Host choice: hosts that cannot take the game stay visible, disabled, with the reason. */
export function HostPicker({ hosts, currencyName, value, onValueChange, error, errorId }: HostPickerProps) {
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
				const unaffordable = host.eligible && !host.affordable;
				const blocked = !host.eligible || unaffordable;
				const note = host.reason
					? (REASON_TEXT[host.reason] ?? "This host cannot take the game")
					: unaffordable
						? `Not enough ${currencyName ?? "currency"}: a server costs ${host.cost} here`
						: currencyName && host.cost > 0
							? `Costs ${host.cost} ${currencyName}`
							: null;
				return (
					<label key={host.id} className={classes.choice} data-disabled={blocked ? "true" : undefined}>
						<input
							type="radio"
							name="host"
							value={host.id}
							checked={value === host.id}
							disabled={blocked}
							aria-describedby={note ? reasonId : undefined}
							onChange={() => onValueChange(host.id)}
						/>
						<span className={classes.choiceBody}>
							<span className={classes.choiceTitle}>{host.name}</span>
							<span className={classes.choiceMeta}>
								<Badge tone={host.status === "online" ? "success" : "neutral"}>{host.status}</Badge>
								{host.os ? <Badge>{host.os === "windows" ? "Windows" : "Linux"}</Badge> : null}
							</span>
							{note ? (
								<span id={reasonId} className={classes.reason}>
									{note}
								</span>
							) : null}
						</span>
					</label>
				);
			})}
		</div>
	);
}
