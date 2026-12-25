import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Section } from "@/components/layout";
import { Alert, ErrorState, Skeleton, Switch, Text } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { notificationsApi } from "./api";
import classes from "./Notifications.module.css";

/** Which events also go to the account's email address; in-app notifications are always on. */
export function NotificationPreferences() {
	const client = useQueryClient();
	const query = useQuery({ queryKey: queryKeys.notifications.preferences(), queryFn: () => notificationsApi.preferences(), retry: false });
	const save = useMutation({
		mutationFn: (email: string[]) => notificationsApi.saveEmailEvents(email),
		onSuccess: (data) => client.setQueryData(queryKeys.notifications.preferences(), data),
	});

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		return (
			<ErrorState
				message={query.error instanceof ApiError ? query.error.message : "Could not load the preferences"}
				onRetry={() => void query.refetch()}
			/>
		);
	}
	const { events, address_verified: verified, email_ready: ready } = query.data;
	const chosen = events.filter((event) => event.email).map((event) => event.id);
	const toggle = (id: string, on: boolean): void => save.mutate(on ? [...chosen, id] : chosen.filter((entry) => entry !== id));

	return (
		<Section title="Email notifications">
			<Text tone="muted">Every event appears in the notification centre. Choose the ones you also want by email.</Text>
			{verified ? null : (
				<Alert tone="warning" role="note">
					Your email address is not verified, so no email is sent. Verify it on the <Link to="/account/security">security page</Link>.
				</Alert>
			)}
			{ready ? null : (
				<Alert tone="warning" role="note">
					The server cannot send email yet. An admin has to set up and test the mail server first.
				</Alert>
			)}
			<ul className={classes.events}>
				{events.map((event) => (
					<li key={event.id}>
						<Switch
							label={`${event.label} by email`}
							checked={event.email}
							disabled={save.isPending}
							onCheckedChange={(on) => toggle(event.id, on)}
						/>
					</li>
				))}
			</ul>
			{save.isError ? <Alert tone="error">{save.error instanceof ApiError ? save.error.message : "Could not save the preferences"}</Alert> : null}
		</Section>
	);
}
