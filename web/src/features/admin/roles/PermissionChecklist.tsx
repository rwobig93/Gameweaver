import { useQuery } from "@tanstack/react-query";
import { FilterItem } from "@/components/filter";
import { Checkbox, CheckboxGroup, ErrorState, Skeleton } from "@/components/ui";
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
	/** When set, only these verbs are listed. */
	shownVerbs?: readonly string[];
	/** The stored verbs, where a change of the selection is saved later; the page filter counts the differences. */
	savedVerbs?: readonly string[];
	/** Shows the name of the checklist above it, not only to assistive technology. */
	showLabel?: boolean;
	readOnly?: boolean;
}

/** Verbs of the permission catalog as a checklist grouped by area, each named by what it allows. */
export function PermissionChecklist({
	label,
	selected,
	onChange,
	editableVerbs,
	shownVerbs,
	savedVerbs,
	showLabel = false,
	readOnly = false,
}: PermissionChecklistProps) {
	const catalog = useQuery({ queryKey: queryKeys.admin.catalog(), queryFn: () => rolesApi.catalog(), retry: false, staleTime: 60_000 });
	if (catalog.isPending) {
		return <Skeleton shape="block" />;
	}
	if (catalog.isError) {
		const error = describeError(catalog.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void catalog.refetch()} />;
	}

	return (
		<CheckboxGroup label={label} hideLabel={!showLabel}>
			{groupVerbs(shownVerbs ? catalog.data.verbs.filter((entry) => shownVerbs.includes(entry.verb)) : catalog.data.verbs).map((group) => (
				<CheckboxGroup key={group.name} className={classes.permissionGroup} label={group.name} columns>
					{group.verbs.map((entry) => {
						const checked = selected.includes(entry.verb);
						return (
							<FilterItem
								key={entry.verb}
								terms={[entry.description, entry.verb, group.name, checked ? "on" : "off"]}
								changed={savedVerbs !== undefined && savedVerbs.includes(entry.verb) !== checked}
							>
								<Checkbox
									label={entry.description}
									hint={<span className={classes.key}>{entry.verb}</span>}
									disabled={readOnly || (editableVerbs !== undefined && !editableVerbs.includes(entry.verb))}
									checked={checked}
									onCheckedChange={(on) => onChange(on ? [...selected, entry.verb] : selected.filter((verb) => verb !== entry.verb))}
								/>
							</FilterItem>
						);
					})}
				</CheckboxGroup>
			))}
		</CheckboxGroup>
	);
}
