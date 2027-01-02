import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { CardGrid, EntityCard, ListToolbar } from "@/components/data";
import { filterTerms, matchesFilter } from "@/components/filter";
import { Section } from "@/components/layout";
import {
	Alert,
	Badge,
	Button,
	CheckboxGroup,
	ConfirmDestructive,
	EmptyState,
	ErrorState,
	PasswordField,
	Select,
	Skeleton,
	Switch,
	Text,
	TextField,
} from "@/components/ui";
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
			aria-label="New channel"
			onSubmit={(event) => {
				event.preventDefault();
				create.mutate();
			}}
		>
			<Section
				title="New channel"
				footer={
					<>
						<Button intent="neutral" onClick={onDone}>
							Cancel
						</Button>
						<Button type="submit" variant="filled" disabled={!valid || create.isPending}>
							Create channel
						</Button>
					</>
				}
			>
				<Select showLabel label="Type" options={KINDS} value={kind} onValueChange={(value) => setKind(value as ChannelKind)} />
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
				<CheckboxGroup label="Events">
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
				</CheckboxGroup>
				{create.isError ? <Alert tone="error">{message(create.error, "Could not create the channel")}</Alert> : null}
			</Section>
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
		<EntityCard
			title={channel.name}
			status={
				<span className={classes.badges}>
					<Badge tone="neutral">{channel.kind}</Badge>
					{personalOfAnother ? <Badge tone="neutral">Personal</Badge> : null}
					{status.last_status === "ok" ? <Badge tone="success">Working</Badge> : null}
					{status.last_status === "failed" ? <Badge tone="error">Failing</Badge> : null}
					{channel.enabled ? null : <Badge tone="warning">Disabled</Badge>}
				</span>
			}
			actions={
				<>
					<Switch label="Enabled" checked={channel.enabled} disabled={toggle.isPending} onCheckedChange={(on) => toggle.mutate(on)} />
					<span className={classes.buttons}>
						{personalOfAnother ? null : (
							<Button intent="neutral" disabled={test.isPending} onClick={() => test.mutate()}>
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
					</span>
				</>
			}
		>
			<Text tone="muted" size="sm">
				Sends to {channel.host}: {channel.events.map((id) => labels.get(id) ?? id).join(", ")}
			</Text>
			<Text tone="muted" size="sm">
				{status.queued} queued, {status.failed} failed
				{status.last_attempt_at ? `, last attempt ${formatWhen(status.last_attempt_at)}` : ", no attempt yet"}
			</Text>
			{status.last_error ? (
				<Text tone="error" size="sm">
					Last error: {status.last_error}
				</Text>
			) : null}
			{result ? (
				<Text tone="muted" size="sm" role="status">
					{result}
				</Text>
			) : null}
			{remove.isError ? <Alert tone="error">{message(remove.error, "Could not delete the channel")}</Alert> : null}
		</EntityCard>
	);
}

/**
 * The webhook and Discord channels: add, enable, test and delete; the URL and secret are never shown again.
 * `admin` lists every channel; `own` lists the signed-in account's personal channels, which only receive events about its servers and hosts.
 * It renders page blocks only; the route supplies the `PageLayout` and `PageHeader`.
 */
export function ChannelsPage({ scope = "admin" }: { scope?: ChannelScope }) {
	const [adding, setAdding] = useState(false);
	const [text, setText] = useState("");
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
	const terms = filterTerms(text);
	const shown = new Set(
		channels.data
			.filter((channel) =>
				matchesFilter(
					[
						channel.name,
						channel.kind,
						channel.host,
						channel.enabled ? "Enabled" : "Disabled",
						scope === "admin" && channel.owner_id ? "Personal" : null,
						channel.events.map((id) => labels.get(id) ?? id),
					],
					terms,
				),
			)
			.map((channel) => channel.id),
	);

	return (
		<>
			{channels.data.length > 0 ? <ListToolbar searchLabel="Search channels" text={text} onTextChange={setText} /> : null}
			{adding ? <ChannelForm events={choices} ops={ops} onDone={() => setAdding(false)} /> : null}
			<Section
				title="Channels"
				actions={
					<Button variant={adding ? "outlined" : "filled"} onClick={() => setAdding(true)}>
						Add channel
					</Button>
				}
			>
				{channels.data.length === 0 ? (
					<EmptyState
						level={3}
						title="No channels yet"
						description={
							scope === "own"
								? "Add a webhook or a Discord channel to receive alerts about your own servers and hosts outside the web interface."
								: "Add a webhook or a Discord channel to receive alerts outside the web interface."
						}
					/>
				) : (
					<CardGrid size="list" aria-label="Channels">
						{channels.data.map((channel) => (
							// Hidden rather than left out, so a card keeps the result of its test message
							<div key={channel.id} hidden={!shown.has(channel.id)}>
								<ChannelRow channel={channel} labels={labels} ops={ops} scope={scope} />
							</div>
						))}
					</CardGrid>
				)}
				{channels.data.length > 0 && shown.size === 0 ? <Text tone="muted">No channels match</Text> : null}
			</Section>
		</>
	);
}
