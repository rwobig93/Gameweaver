import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CollapsibleSection, FilterItem, PageFilterBar, PageFilterScope, usePageFilter } from "@/components/filter";
import { ErrorState, Skeleton, Switch, Text, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { AdminPage } from "../AdminPage";
import { adminSettingsApi } from "../settings/api";
import { stepUpEntries } from "./api";

/** The sensitive operation groups that ask for a fresh authenticator code, each with an on or off switch. */
export function SecurityPage() {
	const queryClient = useQueryClient();
	const { toast } = useToast();
	const query = useQuery({ queryKey: queryKeys.admin.settings(), queryFn: () => adminSettingsApi.list(), retry: false, staleTime: 0 });
	const save = useMutation({
		mutationFn: ({ key, value }: { key: string; value: boolean }) => adminSettingsApi.save({ [key]: value }),
		onSuccess: async () => {
			toast({ title: "Saved", tone: "success" });
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.settings() });
		},
	});

	const filter = usePageFilter();
	const error = query.isError ? describeError(query.error) : null;
	const rows = stepUpEntries(query.data?.groups.flatMap((group) => group.settings) ?? []);

	return (
		<AdminPage title="Security" width="form">
			{query.isPending ? (
				<Skeleton shape="block" />
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : (
				<PageFilterScope filter={filter}>
					<PageFilterBar filter={filter} />
					<CollapsibleSection id="security-stepup" title="Ask for a fresh code" flush>
						<div className={classes.block}>
							<Text tone="muted" size="sm">
								A turned-on group asks for a code from the authenticator app before its sensitive actions, at most once every 10 minutes. This
								applies only to people who have MFA set up; accounts without MFA are never blocked. To make MFA mandatory, turn on{" "}
								<strong>Require MFA</strong> for a role on the Roles page. Changing a switch here asks for a code too.
							</Text>
						</div>
						<ul className={classes.list} aria-label="Step-up groups">
							{rows.map(({ group, entry }) => (
								<FilterItem
									key={group.key}
									as="li"
									className={classes.block}
									terms={[group.title, group.covers, group.key, (entry.value as unknown) === true ? "on" : "off", entry.read_only_reason]}
								>
									<Switch
										label={group.title}
										checked={(entry.value as unknown) === true}
										disabled={entry.read_only || save.isPending}
										onCheckedChange={(value) => save.mutate({ key: group.key, value })}
									/>
									<Text tone="muted" size="sm">
										{group.covers}
										<span className={classes.key}>{group.key}</span>
									</Text>
									{entry.read_only ? (
										<Text tone="muted" size="sm">
											{entry.read_only_reason ?? "Set outside the web interface."}
										</Text>
									) : null}
								</FilterItem>
							))}
						</ul>
						{save.error ? (
							<FilterItem className={classes.block} terms={null} error>
								<ActionError error={save.error} />
							</FilterItem>
						) : null}
					</CollapsibleSection>
				</PageFilterScope>
			)}
		</AdminPage>
	);
}
