import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, PasswordField, SectionHeader, Select, Skeleton, Switch, TextField } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { type Channel, type ChannelKind, type ChannelPatch, type ChannelTestResult, type NewChannel, notificationsApi } from "./api";
import { formatWhen } from "./NotificationCenter";
import classes from "./Notifications.module.css";

const KINDS: { value: ChannelKind; label: string }[] = [
	{ value: "webhook", label: "Webhook (signed JSON)" },
	{ value: "discord", label: "Discord webhook" },
];

/** Which API the page talks to: every channel of the installation, or the signed-in account's own. */
export type ChannelScope = "admin" | "own";

interface ChannelOps {
	key: readonly unknown[];
	list: () => Promise<Channel[]>;
	create: (body: NewChannel) => Promise<Channel>;
	update: (id: string, body: ChannelPatch) => Promise<Channel>;
	remove: (id: string) => Promise<void>;
	test: (id: string) => Promise<ChannelTestResult>;
}

function opsFor(scope: ChannelScope): ChannelOps {
	if (scope === "own") {
		return {
			key: queryKeys.notifications.ownChannels(),
			list: () => notificationsApi.ownChannels(),
			create: (body) => notificationsApi.createOwnChannel(body),
			update: (id, body) => notificationsApi.updateOwnChannel(id, body),
			remove: (id) => notificationsApi.deleteOwnChannel(id),
			test: (id) => notificationsApi.testOwnChannel(id),
		};
	}
	return {
		key: queryKeys.admin.notificationChannels(),
		list: () => notificationsApi.channels(),
		create: (body) => notificationsApi.createChannel(body),
		update: (id, body) => notificationsApi.updateChannel(id, body),
		remove: (id) => notificationsApi.deleteChannel(id),
		test: (id) => notificationsApi.testChannel(id),
	};
}

function message(error: unknown, fallback: string): string {
	return error instanceof ApiError ? error.message : fallback;
}

function ChannelForm({ events, ops, onDone }: { events: { id: string; label: string }[]; ops: ChannelOps; onDone: () => void }) {
	const client = useQueryClient();
	const [kind, setKind] = useState<ChannelKind>("webhook");
	const [name, setName] = useState("");
	const [url, setUrl] = useState("");
	const [secret, setSecret] = useState("");
	const [chosen, setChosen] = useState<string[]>([]);
	const create = useMutation({
		mutationFn: () => ops.create({ kind, name: name.trim(), url: url.trim(), events: chosen, ...(kind === "webhook" ? { secret } : {}) }),
		onSuccess: async () => {
			await client.invalidateQueries({ queryKey: ops.key });
			onDone();
		},
	});
	const valid = name.trim() !== "" && url.trim() !== "" && chosen.length > 0 && (kind === "discord" || secret.length >= 16);

	return (
		<form
			className={classes.section}
			aria-label="New channel"
			onSubmit={(event) => {
				event.preventDefault();
				create.mutate();
			}}
		>
			<Select label="Type" options={KINDS} value={kind} onValueChange={(value) => setKind(value as ChannelKind)} />
			<TextField label="Name" name="channel-name" autoComplete="off" value={name} onChange={(event) => setName(event.target.value)} />
			<TextField
				label={kind === "discord" ? "Discord webhook URL" : "URL"}
				name="channel-url"
				autoComplete="off"
				hint={
					kind === "discord"
						? "In Discord: channel settings, Integrations, Webhooks, copy the webhook URL."
						: "https only, unless the host is on the allowed private hosts setting."
				}
				value={url}
				onChange={(event) => setUrl(event.target.value)}
			/>
			{kind === "webhook" ? (
				<PasswordField
					label="Signing secret"
					name="channel-secret"
					allowGenerate
					hint="At least 16 characters. Each request carries an HMAC-SHA-256 signature made with it."
					value={secret}
					onValueChange={setSecret}
				/>
			) : null}
			<fieldset className={classes.section}>
				<legend>Events</legend>
				<ul className={classes.events}>
					{events.map((event) => (
						<li key={event.id}>
							<Switch
								label={event.label}
								checked={chosen.includes(event.id)}
								onCheckedChange={(on) => setChosen(on ? [...chosen, event.id] : chosen.filter((id) => id !== event.id))}
							/>
						</li>
					))}
				</ul>
			</fieldset>
			{create.isError ? (
				<p role="alert" className={classes.alert}>
					{message(create.error, "Could not create the channel")}
				</p>
			) : null}
			<div className={classes.actions}>
				<Button type="submit" variant="filled" disabled={!valid || create.isPending}>
					Create channel
				</Button>
				<Button intent="secondary" onClick={onDone}>
					Cancel
				</Button>
			</div>
		</form>
	);
}

function ChannelRow({ channel, labels, ops, scope }: { channel: Channel; labels: Map<string, string>; ops: ChannelOps; scope: ChannelScope }) {
	const client = useQueryClient();
	const [result, setResult] = useState<string | null>(null);
	const refresh = (): Promise<void> => client.invalidateQueries({ queryKey: ops.key });
	const toggle = useMutation({ mutationFn: (enabled: boolean) => ops.update(channel.id, { enabled }), onSuccess: refresh });
	const remove = useMutation({ mutationFn: () => ops.remove(channel.id), onSuccess: refresh });
	const test = useMutation({
		mutationFn: () => ops.test(channel.id),
		onSuccess: async (outcome) => {
			setResult(outcome.message);
			await refresh();
		},
		onError: (error) => setResult(message(error, "Could not send the test message")),
	});
	const { status } = channel;
	// An administrator may only disable or delete a personal channel.
	const personalOfAnother = scope === "admin" && Boolean(channel.owner_id);

	return (
		<li className={classes.item}>
			<div className={classes.head}>
				<h2 className={classes.title}>{channel.name}</h2>
				<Badge tone="neutral">{channel.kind}</Badge>
				{personalOfAnother ? <Badge tone="neutral">Personal</Badge> : null}
				{status.last_status === "ok" ? <Badge tone="success">Working</Badge> : null}
				{status.last_status === "failed" ? <Badge tone="error">Failing</Badge> : null}
				{channel.enabled ? null : <Badge tone="warning">Disabled</Badge>}
			</div>
			<p className={classes.muted}>
				Sends to {channel.host}: {channel.events.map((id) => labels.get(id) ?? id).join(", ")}
			</p>
			<p className={classes.muted}>
				{status.queued} queued, {status.failed} failed
				{status.last_attempt_at ? `, last attempt ${formatWhen(status.last_attempt_at)}` : ", no attempt yet"}
			</p>
			{status.last_error ? <p className={classes.alert}>Last error: {status.last_error}</p> : null}
			{result ? (
				<p role="status" className={classes.muted}>
					{result}
				</p>
			) : null}
			<div className={classes.actions}>
				<Switch label="Enabled" checked={channel.enabled} disabled={toggle.isPending} onCheckedChange={(on) => toggle.mutate(on)} />
				{personalOfAnother ? null : (
					<Button variant="outlined" disabled={test.isPending} onClick={() => test.mutate()}>
						Send test message
					</Button>
				)}
				<ConfirmDestructive
					targetName={channel.name}
					verb="Delete"
					consequences="Queued deliveries to this channel are dropped."
					onConfirm={() => remove.mutateAsync()}
					trigger={<Button intent="error">Delete</Button>}
				/>
			</div>
			{remove.isError ? (
				<p role="alert" className={classes.alert}>
					{message(remove.error, "Could not delete the channel")}
				</p>
			) : null}
		</li>
	);
}

/**
 * The webhook and Discord channels: add, enable, test and delete; the URL and secret are never shown again.
 * `admin` lists every channel; `own` lists the signed-in account's personal channels, which only receive events about its servers and hosts.
 */
export function ChannelsPage({ scope = "admin" }: { scope?: ChannelScope }) {
	const [adding, setAdding] = useState(false);
	const ops = opsFor(scope);
	const channels = useQuery({ queryKey: ops.key, queryFn: () => ops.list(), retry: false, staleTime: 0 });
	const prefs = useQuery({ queryKey: queryKeys.notifications.preferences(), queryFn: () => notificationsApi.preferences(), retry: false });

	if (channels.isPending || prefs.isPending) {
		return <Skeleton shape="block" />;
	}
	if (channels.isError || prefs.isError) {
		return <ErrorState message={message(channels.error ?? prefs.error, "Could not load the channels")} onRetry={() => void channels.refetch()} />;
	}
	const labels = new Map(prefs.data.events.map((event) => [event.id, event.label]));
	// Update notices are about the installation, not about anything an account owns.
	const choices = scope === "own" ? prefs.data.events.filter((event) => event.id !== "update_available") : prefs.data.events;

	return (
		<div className={classes.stack}>
			<SectionHeader
				title={scope === "own" ? "My notification channels" : "Notification channels"}
				actions={
					<Button variant="filled" onClick={() => setAdding(true)}>
						Add channel
					</Button>
				}
			/>
			{adding ? <ChannelForm events={choices} ops={ops} onDone={() => setAdding(false)} /> : null}
			{channels.data.length === 0 ? (
				<EmptyState
					title="No channels yet"
					description={
						scope === "own"
							? "Add a webhook or a Discord channel to receive alerts about your own servers and hosts outside the web interface."
							: "Add a webhook or a Discord channel to receive alerts outside the web interface."
					}
				/>
			) : (
				<ul className={classes.list} aria-label="Channels">
					{channels.data.map((channel) => (
						<ChannelRow key={channel.id} channel={channel} labels={labels} ops={ops} scope={scope} />
					))}
				</ul>
			)}
		</div>
	);
}
