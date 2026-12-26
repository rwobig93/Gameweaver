import { type GameSystems, SYSTEM_NAMES, SystemBadge, systemsOf } from "@/components/status";
import { Alert, Badge, RadioGroup } from "@/components/ui";
import type { HostOption } from "./api";
import classes from "./Wizard.module.css";

const REASON_TEXT: Record<string, string> = {
	no_permission: "You may not create servers on this host",
	disabled: "The host is disabled",
	offline: "The host is offline",
	no_free_ports: "The host has no free ports for this game",
	server_limit: "The host has reached its limit of servers",
	user_limit: "You have reached the limit of your servers on this host",
	not_enough_ram: "The host does not have enough free memory for this game",
	not_enough_disk: "The host does not have enough free disk space for this game",
	not_enough_cpu: "The host is too busy to take another server",
};

type PickedGame = GameSystems & { name: string };

/** Why a host cannot take the game; the reasons about its system name both the game and the system. */
function reasonText(host: HostOption, game: PickedGame | undefined): string {
	const name = game?.name ?? "This game";
	const needed = game
		? systemsOf(game)
				.map((system) => SYSTEM_NAMES[system])
				.join(" or ")
		: "";
	if (host.reason === "os_unsupported" || host.reason === "os_unknown") {
		if (game && !needed) {
			return `${name} has no system set, so no host can run it`;
		}
		if (host.reason === "os_unknown") {
			return `${name} needs ${needed || "a supported system"}, and this host has not reported its system yet`;
		}
		return `${name} does not run on ${host.os === "windows" ? "Windows" : "Linux"}`;
	}
	return REASON_TEXT[host.reason ?? ""] ?? "This host cannot take the game";
}

/** What to do when none of the hosts can be chosen. */
function noHostText(hosts: readonly HostOption[], game: PickedGame | undefined): string {
	const name = game?.name ?? "this game";
	if (hosts.every((host) => host.reason === "os_unsupported" || host.reason === "os_unknown")) {
		const needed = game ? systemsOf(game).map((system) => SYSTEM_NAMES[system]) : [];
		return needed.length === 0
			? `Set the systems of ${name} on its game page, or choose another game`
			: `Add a ${needed.join(" or ")} host, or choose another game`;
	}
	return `Each host below says why it cannot take ${name}. Fix that or choose another game`;
}

export interface HostPickerProps {
	hosts: readonly HostOption[];
	game?: PickedGame | undefined;
	/** What the currency is called; absent while it is off. */
	currencyName?: string | undefined;
	value: string;
	onValueChange: (id: string) => void;
	error?: string | undefined;
	/** Id of the group, so other content can point at it. */
	errorId: string;
}

/** Host choice: hosts that cannot take the game stay visible, disabled, with the reason. */
export function HostPicker({ hosts, game, currencyName, value, onValueChange, error, errorId }: HostPickerProps) {
	const none = hosts.length > 0 && !hosts.some((host) => host.eligible && host.affordable);
	const picker = (
		<RadioGroup
			id={errorId}
			label="Host"
			hideLabel
			variant="cards"
			error={error}
			value={value}
			onChange={onValueChange}
			options={hosts.map((host) => {
				const unaffordable = host.eligible && !host.affordable;
				const note = host.reason
					? reasonText(host, game)
					: unaffordable
						? `Not enough ${currencyName ?? "currency"}: a server costs ${host.cost} here`
						: currencyName && host.cost > 0
							? `Costs ${host.cost} ${currencyName}`
							: undefined;
				return {
					value: host.id,
					disabled: !host.eligible || unaffordable,
					hint: note,
					label: (
						<span className={classes.choiceLabel}>
							{host.name} <Badge tone={host.status === "online" ? "success" : "neutral"}>{host.status}</Badge>{" "}
							{host.os === "windows" || host.os === "linux" ? <SystemBadge system={host.os} /> : null}
						</span>
					),
				};
			})}
		/>
	);
	return (
		<>
			{none ? (
				<Alert tone="warning" title="No host can be chosen">
					{noHostText(hosts, game)}
				</Alert>
			) : null}
			{picker}
		</>
	);
}
