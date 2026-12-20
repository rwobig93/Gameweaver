import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ErrorState, Skeleton, Switch, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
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

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const rows = stepUpEntries(query.data.groups.flatMap((group) => group.settings));

	return (
		<div className={classes.page}>
			<h1>Security</h1>
			<section className={classes.section} aria-label="MFA step-up">
				<h2>Ask for a fresh code</h2>
				<p className={classes.hint}>
					A turned-on group asks for a code from the authenticator app before its sensitive actions, at most once every 10 minutes. This applies only
					to people who have MFA set up; accounts without MFA are never blocked. To make MFA mandatory, turn on <strong>Require MFA</strong> for a
					role on the Roles page. Changing a switch here asks for a code too.
				</p>
				<ul className={classes.stack} aria-label="Step-up groups">
					{rows.map(({ group, entry }) => (
						<li key={group.key}>
							<Switch
								label={group.title}
								checked={(entry.value as unknown) === true}
								disabled={entry.read_only || save.isPending}
								onCheckedChange={(value) => save.mutate({ key: group.key, value })}
							/>
							<p className={classes.hint}>{group.covers}</p>
							{entry.read_only ? <p className={classes.hint}>{entry.read_only_reason ?? "Set outside the web interface."}</p> : null}
						</li>
					))}
				</ul>
				<ActionError error={save.error} />
			</section>
		</div>
	);
}
