import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, Button, CodeBlock, ErrorState, Skeleton, Switch, Text, TextField, useToast } from "@/components/ui";
import { ConfigEditor } from "@/features/profiles/ConfigEditor";
import { DefinitionEdit } from "@/features/profiles/definition";
import { ProfileWarnings } from "@/features/profiles/ProfileWarnings";
import { VariablesEditor } from "@/features/profiles/VariablesEditor";
import { SecretField } from "@/features/wizard/SecretField";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type SecretKind, type Server, serversApi } from "../api";
import { rowsOfEffective } from "../configRows";
import { useFailureToast } from "../notify";
import { type ServerAccess, VERBS } from "../permissions";
import classes from "../Servers.module.css";
import { textRuleIssue } from "../textRule";
import type { ServerDraft } from "../useServerDraft";
import { ValueNote } from "../ValueNote";

const SECRETS: ReadonlyArray<{ kind: SecretKind; label: string; flag: (server: Server) => boolean }> = [
	{ kind: "password", label: "Join password", flag: (server) => server.password_set },
	{ kind: "admin_password", label: "Admin password", flag: (server) => server.admin_password_set },
	{ kind: "rcon_password", label: "RCON password", flag: (server) => server.rcon_password_set },
	{ kind: "game_token", label: "Game token", flag: (server) => server.game_token_set },
];

/** The token field is there only for a game that takes one, or while an old one is left. */
function secretsOf(server: Server) {
	const takesToken = server.game_token_set || server.value_help.some((value) => value.name === "game_token");
	const labelOf = (kind: SecretKind) => server.value_help.find((value) => value.name === kind)?.label;
	return SECRETS.filter((secret) => secret.kind !== "game_token" || takesToken).map((secret) => ({ ...secret, label: labelOf(secret.kind) ?? secret.label }));
}

function hintOf(isSet: boolean, generated: boolean, needed: boolean, token: boolean): string {
	if (needed && token) {
		return "The game does not start without it.";
	}
	if (needed) {
		return "The game does not start without it. Enter one or have it generated.";
	}
	if (!isSet) {
		return "Not set.";
	}
	return generated ? "Generated. Enter a new value to replace it." : "Set. Enter a new value to replace it.";
}

/** A field sets a new password or clears the old one. The server returns a password only when it made it up, and only when asked. */
function PasswordRow({ server, kind, label, isSet, access }: { server: Server; kind: SecretKind; label: string; isSet: boolean; access: ServerAccess }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [value, setValue] = useState("");
	const [shown, setShown] = useState<string | null>(null);
	const name = label.toLowerCase();
	const generated = server.generated_passwords.includes(kind);
	const needed = server.missing_values.includes(kind);
	const token = kind === "game_token";
	const note = server.value_help.find((value) => value.name === kind);
	const issue = textRuleIssue(note?.rule, value);
	const changed = (title: string) => {
		setValue("");
		setShown(null);
		toast({ title, description: "It applies after the next restart.", tone: "success" });
		void client.invalidateQueries({ queryKey: queryKeys.servers.detail(server.id) });
	};
	const failed = (what: string) => (error: unknown) => {
		access.report(VERBS.edit, error);
		fail(`Could not ${what} the ${name}`, error);
	};
	const save = useMutation({
		mutationFn: (next: string | null) => serversApi.setSecret(server.id, kind, next),
		onSuccess: (_, next) => changed(next === null ? `${label} cleared` : `${label} saved`),
		onError: failed("change"),
	});
	const generate = useMutation({
		mutationFn: () => serversApi.generateSecret(server.id, kind),
		onSuccess: () => changed(`${label} generated`),
		onError: failed("generate"),
	});
	const reveal = useMutation({
		mutationFn: () => serversApi.revealSecret(server.id, kind),
		onSuccess: setShown,
		onError: failed("show"),
		gcTime: 0,
	});
	return (
		<Stack gap="sm">
			<SecretField
				label={label}
				hint={hintOf(isSet, generated, needed, token)}
				value={value}
				onValueChange={setValue}
				error={issue ?? undefined}
				rule={note?.rule}
			/>
			{note ? <ValueNote help={note.help} url={note.url} /> : null}
			{shown !== null && generated ? <CodeBlock code={shown} label={`Generated ${name}`} /> : null}
			<Stack direction="row" gap="sm">
				<Button intent="neutral" pending={save.isPending} disabled={value === "" || issue !== null} onClick={() => save.mutate(value)}>
					Save {name}
				</Button>
				{needed && !token ? (
					<Button intent="neutral" pending={generate.isPending} onClick={() => generate.mutate()}>
						Generate and save
					</Button>
				) : null}
				{generated ? (
					<Button intent="neutral" pending={reveal.isPending} onClick={() => (shown === null ? reveal.mutate() : setShown(null))}>
						{shown === null ? "Show" : "Hide"}
					</Button>
				) : null}
				{isSet ? (
					<Button intent="neutral" disabled={save.isPending} onClick={() => save.mutate(null)}>
						Clear
					</Button>
				) : null}
			</Stack>
		</Stack>
	);
}

/** What the game gets while the limit is empty, when its definition says so. */
function limitHint(server: Server, name: "max_players" | "memory_min_mb" | "memory_max_mb"): string | undefined {
	const fallback = server.value_help.find((value) => value.name === name)?.default;
	return typeof fallback === "number" ? `Empty for ${fallback}` : undefined;
}

export interface ConfigTabProps {
	server: Server;
	draft: ServerDraft;
	access: ServerAccess;
}

/** Server settings and the effective configuration with the layer each value comes from; values are edited in edit mode. */
export function ConfigTab({ server, draft, access }: ConfigTabProps) {
	const config = useQuery({ queryKey: queryKeys.servers.config(server.id), queryFn: () => serversApi.effectiveConfig(server.id), retry: false });
	const overlay = draft.overlay;
	const rows = useMemo(() => (config.data ? rowsOfEffective(config.data.resolved, overlay ?? DefinitionEdit.emptyOverlay()) : []), [config.data, overlay]);
	const readOnly = !draft.editing;
	const { fields, invalid } = draft;
	const nameRule = server.value_help.find((value) => value.name === "server_name")?.rule;
	// A name from before the game had a rule stays until somebody changes it
	const nameIssue = fields.name.trim() === server.name ? undefined : (textRuleIssue(nameRule, fields.name.trim()) ?? undefined);
	const editableConfig = draft.editing && overlay !== null;

	return (
		<Stack gap="lg">
			<Section title="Server settings">
				<div className={classes.fields}>
					<TextField
						label="Name"
						value={fields.name}
						readOnly={readOnly}
						error={invalid.has("name") ? "A name is required" : nameIssue}
						maxLength={100}
						onChange={(event) => draft.setField("name", event.target.value)}
					/>
					<TextField
						label="Player limit"
						inputMode="numeric"
						value={fields.maxPlayers}
						readOnly={readOnly}
						hint={limitHint(server, "max_players") ?? "Empty for the game's default"}
						error={invalid.has("maxPlayers") ? "Enter a whole number" : undefined}
						onChange={(event) => draft.setField("maxPlayers", event.target.value)}
					/>
					<TextField
						label="Minimum memory (MB)"
						inputMode="numeric"
						value={fields.memoryMin}
						readOnly={readOnly}
						hint={limitHint(server, "memory_min_mb")}
						error={invalid.has("memoryMin") ? "Enter a whole number" : undefined}
						onChange={(event) => draft.setField("memoryMin", event.target.value)}
					/>
					<TextField
						label="Maximum memory (MB)"
						inputMode="numeric"
						value={fields.memoryMax}
						readOnly={readOnly}
						hint={limitHint(server, "memory_max_mb")}
						error={invalid.has("memoryMax") ? "Enter a whole number" : undefined}
						onChange={(event) => draft.setField("memoryMax", event.target.value)}
					/>
				</div>
				<Switch
					label="Private (hidden from people without a grant)"
					checked={fields.isPrivate}
					disabled={readOnly}
					onCheckedChange={(next) => draft.setField("isPrivate", next)}
				/>
			</Section>

			<Section title="Passwords">
				{access.can(VERBS.edit) ? (
					<div className={classes.fields}>
						{secretsOf(server).map((secret) => (
							<PasswordRow
								key={secret.kind}
								server={server}
								kind={secret.kind}
								label={secret.label}
								isSet={secret.flag(server)}
								access={access}
							/>
						))}
					</div>
				) : (
					<Text tone="muted">You need the edit permission to see or change passwords.</Text>
				)}
			</Section>

			<Section title="Configuration">
				{config.isPending ? (
					<div role="status" aria-label="Loading configuration">
						<Skeleton shape="block" />
					</div>
				) : config.isError ? (
					<ErrorState message={describeError(config.error).message} onRetry={() => void config.refetch()} retryPending={config.isFetching} />
				) : (
					<>
						{config.data.issues.length > 0 ? (
							<Alert tone="warning">
								<ul aria-label="Configuration problems">
									{config.data.issues.map((issue) => (
										<li key={`${issue.location}:${issue.message}`}>{issue.message}</li>
									))}
								</ul>
							</Alert>
						) : null}
						<ProfileWarnings resolve={config.data.resolved.warnings} overlaps={config.data.warnings} />
						{draft.overlayUnavailable ? (
							<Alert tone="warning">The server&apos;s own overrides could not be loaded, so values cannot be edited here.</Alert>
						) : null}
						{draft.editing && overlay === null && !draft.overlayUnavailable ? <Skeleton shape="text" /> : null}
						<VariablesEditor
							variables={config.data.resolved.variables}
							overlay={overlay}
							readOnly={!editableConfig}
							onChange={(name, value) => draft.setOverlay(DefinitionEdit.setVariable(overlay ?? DefinitionEdit.emptyOverlay(), name, value))}
						/>
						<ConfigEditor
							rows={rows}
							readOnly={!editableConfig}
							onChange={(row, value) => draft.setOverlay(DefinitionEdit.setOverlayValue(overlay ?? DefinitionEdit.emptyOverlay(), row, value))}
							onReset={(row) => draft.setOverlay(DefinitionEdit.resetOverlayValue(overlay ?? DefinitionEdit.emptyOverlay(), row))}
						/>
						{config.data.shared_profile_id ? (
							<Text tone="muted">Values marked Shared come from the shared profile this server inherits from.</Text>
						) : null}
					</>
				)}
			</Section>
		</Stack>
	);
}
