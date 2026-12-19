import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";
import { Badge, Button, ErrorState, SectionHeader, Skeleton, Switch, TextField, useToast } from "@/components/ui";
import { ConfigEditor } from "@/features/profiles/ConfigEditor";
import { DefinitionEdit } from "@/features/profiles/definition";
import { SecretField } from "@/features/wizard/SecretField";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type Server, serversApi } from "../api";
import { rowsOfEffective } from "../configRows";
import { useFailureToast } from "../notify";
import { type ServerAccess, VERBS } from "../permissions";
import classes from "../Servers.module.css";
import type { ServerDraft } from "../useServerDraft";

type SecretKind = "password" | "admin_password" | "rcon_password";

const SECRETS: ReadonlyArray<{ kind: SecretKind; label: string; flag: (server: Server) => boolean }> = [
	{ kind: "password", label: "Join password", flag: (server) => server.password_set },
	{ kind: "admin_password", label: "Admin password", flag: (server) => server.admin_password_set },
	{ kind: "rcon_password", label: "RCON password", flag: (server) => server.rcon_password_set },
];

/** Passwords are write-only: the server never returns them, so a field only sets a new value or clears the old one. */
function PasswordRow({ server, kind, label, isSet, access }: { server: Server; kind: SecretKind; label: string; isSet: boolean; access: ServerAccess }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [value, setValue] = useState("");
	const save = useMutation({
		mutationFn: (next: string | null) => serversApi.setSecret(server.id, kind, next),
		onSuccess: (_, next) => {
			setValue("");
			toast({ title: next === null ? `${label} cleared` : `${label} saved`, description: "It applies after the next restart.", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.detail(server.id) });
		},
		onError: (error) => {
			access.report(VERBS.edit, error);
			fail(`Could not change the ${label.toLowerCase()}`, error);
		},
	});
	return (
		<div className={classes.stack}>
			<SecretField label={label} hint={isSet ? "Set. Enter a new value to replace it." : "Not set."} value={value} onValueChange={setValue} />
			<div className={classes.row}>
				<Button pending={save.isPending} disabled={value === ""} onClick={() => save.mutate(value)}>
					Save {label.toLowerCase()}
				</Button>
				{isSet ? (
					<Button intent="error" disabled={save.isPending} onClick={() => save.mutate(null)}>
						Clear
					</Button>
				) : null}
			</div>
		</div>
	);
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
	const editableConfig = draft.editing && overlay !== null;

	return (
		<div className={classes.stack}>
			<section className={classes.stack} aria-label="Server settings">
				<SectionHeader title="Settings" level={2} actions={draft.editing ? <Badge tone="warning">Editing</Badge> : null} />
				<div className={classes.fields}>
					<TextField
						label="Name"
						value={fields.name}
						readOnly={readOnly}
						error={invalid.has("name") ? "A name is required" : undefined}
						maxLength={100}
						onChange={(event) => draft.setField("name", event.target.value)}
					/>
					<TextField
						label="Player limit"
						inputMode="numeric"
						value={fields.maxPlayers}
						readOnly={readOnly}
						hint="Empty for the game's default"
						error={invalid.has("maxPlayers") ? "Enter a whole number" : undefined}
						onChange={(event) => draft.setField("maxPlayers", event.target.value)}
					/>
					<TextField
						label="Minimum memory (MB)"
						inputMode="numeric"
						value={fields.memoryMin}
						readOnly={readOnly}
						error={invalid.has("memoryMin") ? "Enter a whole number" : undefined}
						onChange={(event) => draft.setField("memoryMin", event.target.value)}
					/>
					<TextField
						label="Maximum memory (MB)"
						inputMode="numeric"
						value={fields.memoryMax}
						readOnly={readOnly}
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
			</section>

			<section className={classes.stack} aria-label="Passwords">
				<SectionHeader title="Passwords" level={2} />
				{access.can(VERBS.edit) ? (
					<div className={classes.fields}>
						{SECRETS.map((secret) => (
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
					<p className={classes.muted}>You need the edit permission to change passwords. Passwords are never shown.</p>
				)}
			</section>

			<section className={classes.stack} aria-label="Configuration">
				<SectionHeader title="Configuration" level={2} />
				{config.isPending ? (
					<div role="status" aria-label="Loading configuration">
						<Skeleton shape="block" />
					</div>
				) : config.isError ? (
					<ErrorState message={describeError(config.error).message} onRetry={() => void config.refetch()} retryPending={config.isFetching} />
				) : (
					<>
						{config.data.issues.length > 0 ? (
							<ul className={classes.list} aria-label="Configuration problems">
								{config.data.issues.map((issue) => (
									<li key={`${issue.location}:${issue.message}`} className={classes.banner}>
										{issue.message}
									</li>
								))}
							</ul>
						) : null}
						{draft.overlayUnavailable ? (
							<p className={classes.banner} role="status">
								The server&apos;s own overrides could not be loaded, so values cannot be edited here.
							</p>
						) : null}
						{draft.editing && overlay === null && !draft.overlayUnavailable ? <Skeleton shape="text" /> : null}
						<ConfigEditor
							rows={rows}
							readOnly={!editableConfig}
							onChange={(row, value) => draft.setOverlay(DefinitionEdit.setOverlayValue(overlay ?? DefinitionEdit.emptyOverlay(), row, value))}
							onReset={(row) => draft.setOverlay(DefinitionEdit.resetOverlayValue(overlay ?? DefinitionEdit.emptyOverlay(), row))}
						/>
						{config.data.shared_profile_id ? (
							<p className={classes.muted}>Values marked Shared come from the shared profile this server inherits from.</p>
						) : null}
					</>
				)}
			</section>
		</div>
	);
}
