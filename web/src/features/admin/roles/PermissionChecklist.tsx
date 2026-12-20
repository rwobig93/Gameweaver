import { useQuery } from "@tanstack/react-query";
import { ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "../Admin.module.css";
import { rolesApi } from "./api";
import { groupVerbs } from "./groups";

export interface PermissionChecklistProps {
	/** Accessible name of the whole checklist. */
	label: string;
	selected: readonly string[];
	onChange: (verbs: string[]) => void;
	/** When set, only these verbs can be toggled; the editor cannot change what it does not hold itself. */
	editableVerbs?: readonly string[];
	readOnly?: boolean;
}

/** Every verb of the permission catalogue as a checklist grouped by area. */
export function PermissionChecklist({ label, selected, onChange, editableVerbs, readOnly = false }: PermissionChecklistProps) {
	const catalog = useQuery({ queryKey: queryKeys.admin.catalog(), queryFn: () => rolesApi.catalog(), retry: false, staleTime: 60_000 });
	if (catalog.isPending) {
		return <Skeleton shape="block" />;
	}
	if (catalog.isError) {
		const error = describeError(catalog.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void catalog.refetch()} />;
	}
	const toggle = (verb: string, on: boolean): void => onChange(on ? [...selected, verb] : selected.filter((entry) => entry !== verb));

	return (
		<fieldset className={classes.stack}>
			<legend className="gw-sr-only">{label}</legend>
			{groupVerbs(catalog.data.verbs).map((group) => (
				<fieldset key={group.name} className={classes.checks}>
					<legend>{group.name}</legend>
					{group.verbs.map((entry) => (
						<label key={entry.verb} className={classes.check}>
							<input
								type="checkbox"
								checked={selected.includes(entry.verb)}
								disabled={readOnly || (editableVerbs !== undefined && !editableVerbs.includes(entry.verb))}
								onChange={(event) => toggle(entry.verb, event.target.checked)}
							/>
							<code>{entry.verb}</code>
							<span className={classes.hint}>{entry.description}</span>
						</label>
					))}
				</fieldset>
			))}
		</fieldset>
	);
}
