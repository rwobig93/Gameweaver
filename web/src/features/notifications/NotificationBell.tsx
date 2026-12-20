import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { MdNotifications } from "react-icons/md";
import { IconButton, type ToastTone, useToast } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { notificationsApi } from "./api";
import classes from "./Notifications.module.css";

const TONES: Record<string, ToastTone> = { info: "info", success: "success", warning: "warning", error: "error" };

/** Largest count shown as a number. */
export const COUNT_CAP = 99;

export function countLabel(unread: number): string {
	return unread > COUNT_CAP ? `${COUNT_CAP}+` : String(unread);
}

/**
 * Bell in the app bar: the unread count follows the account's `notifications` topic, and each new notification also shows as
 * a toast (errors stay until dismissed).
 */
export function NotificationBell({ userId }: { userId: string }) {
	const navigate = useNavigate();
	const { toast } = useToast();
	const client = useQueryClient();
	const query = useQuery({
		queryKey: queryKeys.notifications.unread(),
		queryFn: async () => (await notificationsApi.list({ unread: true, limit: 1 })).unread,
		retry: false,
	});

	useTopic(
		`notifications:${userId}`,
		(payload) => {
			if (payload.type === "notification") {
				toast({
					title: payload.notification.title,
					...(payload.notification.body ? { description: payload.notification.body } : {}),
					tone: TONES[payload.notification.level] ?? "info",
				});
			}
			if (payload.type === "notification" || payload.type === "notification_read" || payload.type === "notifications_read_all") {
				void client.invalidateQueries({ queryKey: queryKeys.notifications.all() });
			}
		},
		{ onResync: () => void client.invalidateQueries({ queryKey: queryKeys.notifications.all() }) },
	);

	const unread = query.data ?? 0;
	return (
		<span className={classes.bell}>
			<IconButton
				label={unread > 0 ? `Notifications, ${unread} unread` : "Notifications"}
				intent="secondary"
				onClick={() => void navigate({ to: "/notifications" })}
			>
				<MdNotifications />
			</IconButton>
			{unread > 0 ? (
				<span className={classes.count} aria-hidden="true" data-testid="notification-count">
					{countLabel(unread)}
				</span>
			) : null}
		</span>
	);
}
