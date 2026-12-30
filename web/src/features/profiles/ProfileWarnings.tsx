import { Alert } from "@/components/ui";
import type { components } from "@/lib/api/gen/schema";
import type { ResolveWarning } from "./definition";

type Issue = components["schemas"]["IssueView"];

export interface ProfileWarningsProps {
	/** Changes of a layer that found nothing to apply to, from the resolved definition. */
	resolve?: readonly ResolveWarning[] | undefined;
	/** Config items that stand in each other's way or are never written. */
	overlaps?: readonly Issue[] | undefined;
}

const LAYER_NAMES: Record<ResolveWarning["layer"], string> = {
	game_default: "The default profile",
	shared_profile: "The shared profile",
	server_override: "The server's own profile",
};

/** What a resolve warning means for the person who wrote the change. */
export function describeWarning({ layer, code, target }: ResolveWarning): string {
	const who = LAYER_NAMES[layer] ?? "A profile";
	switch (code) {
		case "unknown_resource":
			return `${who} changes the resource ${target}, which the game does not have, so the change does nothing`;
		case "unknown_item":
			return `${who} removes the setting ${target}, which the game does not have`;
		case "unknown_step":
			return `${who} changes the start-up step ${target}, which the game does not have, so the change does nothing`;
		case "unknown_option":
			return `${who} switches the start-up option ${target}, which the game does not have, so the change does nothing`;
		case "redefine_ignored":
			return `${who} adds the resource ${target}, which the game already has; the one of the game applies`;
		case "step_replaced":
			return `${who} replaces the start-up step ${target} of the game`;
		case "missing_value":
			return `${who} changes the setting ${target} without a value, so the change does nothing`;
		case "unknown_port":
			return `${who} uses the port ${target}, which the game does not have, so the check or query is left out`;
		case "check_without_query":
			return `${who} waits for a query answer, but the server has no query, so the check is left out`;
		case "unknown_variable":
			return `${who} sets the option ${target}, which the game does not have, so the change does nothing`;
		case "value_not_offered":
			return `${who} sets the option ${target} to a value the game does not offer, so the change does nothing`;
		default:
			return `${who} has a change that does not apply: ${target}`;
	}
}

/** Things about a profile that stop nothing but may not do what its author expects. Shows nothing when there are none. */
export function ProfileWarnings({ resolve = [], overlaps = [] }: ProfileWarningsProps) {
	if (resolve.length === 0 && overlaps.length === 0) {
		return null;
	}
	const lines = [...resolve.map(describeWarning), ...overlaps.map((issue) => issue.message)];
	return (
		<Alert tone="warning" role="note">
			<ul aria-label="Profile warnings">
				{[...new Set(lines)].map((line) => (
					<li key={line}>{line}</li>
				))}
			</ul>
		</Alert>
	);
}
