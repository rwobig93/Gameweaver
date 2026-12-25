import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { CardGrid, EntityCard, ListToolbar } from "@/components/data";
import { Alert, Badge, type BadgeTone, Button, EmptyState, ErrorState, Select, Skeleton, Switch, Text } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type NotificationItem, type NotificationLevel, notificationsApi, PAGE_SIZE } from "./api";
import classes from "./Notifications.module.css";

const LEVEL_TONES: Record<NotificationLevel, BadgeTone> = { info: "info", success: "success", warning: "warning", error: "error" };

const LEVEL_FILTERS = [
	{ value: "all", label: "All levels" },
	{ value: "error", label: "Errors" },
	{ value: "warning", label: "Warnings" },
	{ value: "success", label: "Successes" },
	{ value: "info", label: "Information" },
];

/** Shown time of a stored RFC 3339 timestamp. */
export function formatWhen(value: string): string {
	return formatDateTime(value);
}

function NotificationRow({ item, onRead }: { item: NotificationItem; onRead: (id: string) => void }) {
	const unread = item.read_at === null || item.read_at === undefined;
	return (
		<EntityCard
			level={2}
			title={item.title}
			selected={unread}
			status={
				<span className={classes.badges}>
					<Badge tone={LEVEL_TONES[item.level]}>{item.level}</Badge>
					{unread ? <Badge tone="primary">Unread</Badge> : null}
				</span>
			}
			subtitle={formatWhen(item.created_at)}
			actions={
				item.link || unread ? (
					<>
						{item.link ? (
							<Button asChild>
								<Link to={item.link as "/"} onClick={() => unread && onRead(item.id)}>
									Open
								</Link>
							</Button>
						) : null}
						{unread ? (
							<Button intent="neutral" onClick={() => onRead(item.id)}>
								Mark read
							</Button>
						) : null}
					</>
				) : undefined
			}
		>
			{item.body ? <p className={classes.body}>{item.body}</p> : null}
		</EntityCard>
	);
}

/** The signed-in account's notifications: filter by unread and level, mark read and open the entity behind each. */
export function NotificationCenter() {
	const client = useQueryClient();
	const [unreadOnly, setUnreadOnly] = useState(false);
	const [level, setLevel] = useState("all");
	const query = useInfiniteQuery({
		queryKey: queryKeys.notifications.list(unreadOnly),
		queryFn: ({ pageParam }) => notificationsApi.list({ unread: unreadOnly, limit: PAGE_SIZE, ...(pageParam ? { before: pageParam } : {}) }),
		initialPageParam: "",
		getNextPageParam: (last) => last.next_before ?? undefined,
		retry: false,
	});
	const refresh = (): Promise<void> => client.invalidateQueries({ queryKey: queryKeys.notifications.all() });
	const markRead = useMutation({ mutationFn: (id: string) => notificationsApi.markRead(id), onSuccess: refresh });
	const markAll = useMutation({ mutationFn: () => notificationsApi.markAllRead(), onSuccess: refresh });

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		return (
			<ErrorState
				message={query.error instanceof ApiError ? query.error.message : "Could not load the notifications"}
				onRetry={() => void query.refetch()}
			/>
		);
	}
	const unread = query.data.pages[0]?.unread ?? 0;
	const items = query.data.pages.flatMap((page) => page.items).filter((item) => level === "all" || item.level === level);

	return (
		<>
			<ListToolbar
				activeChildren={(unreadOnly ? 1 : 0) + (level === "all" ? 0 : 1)}
				end={
					<>
						<Text as="span" tone="muted" size="sm" aria-live="polite">
							{unread === 0 ? "Nothing unread" : `${unread} unread`}
						</Text>
						<Button intent="neutral" disabled={unread === 0 || markAll.isPending} onClick={() => markAll.mutate()}>
							Mark all read
						</Button>
					</>
				}
			>
				<Switch label="Unread only" checked={unreadOnly} onCheckedChange={setUnreadOnly} />
				<Select label="Level" options={LEVEL_FILTERS} value={level} onValueChange={setLevel} />
			</ListToolbar>
			{markRead.isError || markAll.isError ? <Alert tone="error">Could not update the notifications</Alert> : null}
			{items.length === 0 ? (
				<EmptyState
					title="No notifications"
					description={unreadOnly ? "Everything has been read." : "Events such as failed backups and offline hosts show up here."}
				/>
			) : (
				<CardGrid size="list" aria-label="Notifications">
					{items.map((item) => (
						<NotificationRow key={item.id} item={item} onRead={(id) => markRead.mutate(id)} />
					))}
				</CardGrid>
			)}
			{query.hasNextPage ? (
				<div>
					<Button intent="neutral" disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>
						Load older
					</Button>
				</div>
			) : null}
		</>
	);
}
