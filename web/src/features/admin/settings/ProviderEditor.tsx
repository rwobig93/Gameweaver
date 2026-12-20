import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Button, PasswordField, Select, Switch, TextField } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { adminSettingsApi, type ProviderInput, type ProviderKind, type ProviderView, type RoleMapping } from "./api";
import classes from "./Settings.module.css";

const KIND_OPTIONS: { value: ProviderKind; label: string }[] = [
	{ value: "oidc", label: "OpenID Connect (generic)" },
	{ value: "google", label: "Google" },
	{ value: "discord", label: "Discord" },
	{ value: "spotify", label: "Spotify" },
];

const SLUG = /^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$/;

interface FormState {
	slug: string;
	kind: ProviderKind;
	display_name: string;
	enabled: boolean;
	issuer: string;
	client_id: string;
	client_secret: string;
	clear_client_secret: boolean;
	scopes: string;
	username_claim: string;
	groups_claim: string;
	role_mappings: RoleMapping[];
	allow_auto_provision: boolean;
	satisfies_mfa: boolean;
}

function initial(provider: ProviderView | null): FormState {
	return {
		slug: provider?.slug ?? "",
		kind: provider?.kind ?? "oidc",
		display_name: provider?.display_name ?? "",
		enabled: provider?.enabled ?? true,
		issuer: provider?.issuer ?? "",
		client_id: provider?.client_id ?? "",
		client_secret: "",
		clear_client_secret: false,
		scopes: provider ? provider.scopes.join(" ") : "",
		username_claim: provider?.username_claim ?? "",
		groups_claim: provider?.groups_claim ?? "",
		role_mappings: provider?.role_mappings ?? [],
		allow_auto_provision: provider?.allow_auto_provision ?? false,
		satisfies_mfa: provider?.satisfies_mfa ?? false,
	};
}

function toInput(state: FormState, existing: ProviderView | null): ProviderInput {
	const optional = (text: string): string | null => (text.trim() === "" ? null : text.trim());
	const scopes = state.scopes.split(/[\s,]+/).filter((scope) => scope !== "");
	return {
		display_name: state.display_name.trim(),
		enabled: state.enabled,
		issuer: state.kind === "oidc" ? optional(state.issuer) : null,
		authorization_url: existing?.authorization_url ?? null,
		token_url: existing?.token_url ?? null,
		userinfo_url: existing?.userinfo_url ?? null,
		client_id: state.client_id.trim(),
		...(state.client_secret !== "" ? { client_secret: state.client_secret } : {}),
		clear_client_secret: state.clear_client_secret,
		scopes: scopes.length > 0 ? scopes : null,
		...(optional(state.username_claim) ? { username_claim: optional(state.username_claim) } : {}),
		groups_claim: optional(state.groups_claim),
		role_mappings: state.role_mappings.filter((mapping) => mapping.group.trim() !== "" && mapping.role_id !== ""),
		allow_auto_provision: state.allow_auto_provision,
		satisfies_mfa: state.satisfies_mfa,
	};
}

export interface ProviderEditorProps {
	/** The provider being edited; `null` creates one. */
	provider: ProviderView | null;
	onDone: () => void;
}

/** Creates or edits an identity provider; the client secret is write-only and the group-to-role mapping is edited inline. */
export function ProviderEditor({ provider, onDone }: ProviderEditorProps) {
	const [state, setState] = useState(() => initial(provider));
	const roles = useQuery({ queryKey: queryKeys.admin.roles(), queryFn: () => adminSettingsApi.roles(), retry: false });
	const edit = (patch: Partial<FormState>): void => setState((current) => ({ ...current, ...patch }));
	const creating = provider === null;

	const save = useMutation({
		mutationFn: () => {
			const input = toInput(state, provider);
			return provider
				? adminSettingsApi.updateProvider(provider.id, provider.version, input)
				: adminSettingsApi.createProvider(state.slug.trim(), state.kind, input);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.providers() });
			onDone();
		},
	});

	const roleOptions = (roles.data ?? []).map((role) => ({ value: role.id, label: role.name }));
	const slugOk = !creating || SLUG.test(state.slug.trim());
	const valid = slugOk && state.display_name.trim() !== "" && state.client_id.trim() !== "" && (state.kind !== "oidc" || state.issuer.trim() !== "");
	const supportsMfa = state.kind === "oidc" || state.kind === "google";

	const setMapping = (index: number, patch: Partial<RoleMapping>): void =>
		edit({ role_mappings: state.role_mappings.map((mapping, i) => (i === index ? { ...mapping, ...patch } : mapping)) });

	return (
		<form
			className={classes.section}
			aria-label={creating ? "New sign-in provider" : `Edit ${provider.display_name}`}
			onSubmit={(event) => {
				event.preventDefault();
				save.mutate();
			}}
		>
			{creating ? (
				<>
					<Select label="Provider type" options={KIND_OPTIONS} value={state.kind} onValueChange={(kind) => edit({ kind: kind as ProviderKind })} />
					<TextField
						label="Name in the address"
						name="provider-slug"
						autoComplete="off"
						hint="Lowercase letters, digits and dashes. It becomes part of the redirect address."
						error={state.slug !== "" && !slugOk ? "Use lowercase letters, digits and dashes" : undefined}
						value={state.slug}
						onChange={(event) => edit({ slug: event.target.value })}
					/>
				</>
			) : (
				<p className={classes.hint}>
					Type: {provider.kind}, address name: <code>{provider.slug}</code>
				</p>
			)}
			{provider?.redirect_uri ? (
				<p className={classes.hint}>
					Register this redirect address at the provider: <code>{provider.redirect_uri}</code>
				</p>
			) : null}
			<TextField
				label="Name on the sign-in page"
				name="provider-display-name"
				autoComplete="off"
				value={state.display_name}
				onChange={(event) => edit({ display_name: event.target.value })}
			/>
			<Switch label="Allow sign-in with this provider" checked={state.enabled} onCheckedChange={(enabled) => edit({ enabled })} />
			{state.kind === "oidc" ? (
				<TextField
					label="Issuer address"
					name="provider-issuer"
					autoComplete="off"
					value={state.issuer}
					onChange={(event) => edit({ issuer: event.target.value })}
				/>
			) : null}
			<TextField
				label="Client ID"
				name="provider-client-id"
				autoComplete="off"
				value={state.client_id}
				onChange={(event) => edit({ client_id: event.target.value })}
			/>
			<PasswordField
				label="Client secret"
				name="provider-client-secret"
				autoComplete="new-password"
				hint={provider?.client_secret_set ? "A secret is saved. Leave this empty to keep it." : "No secret is saved."}
				value={state.client_secret}
				onValueChange={(client_secret) => edit({ client_secret, clear_client_secret: false })}
			/>
			{provider?.client_secret_set ? (
				<Switch
					label="Remove the saved secret"
					checked={state.clear_client_secret}
					onCheckedChange={(clear_client_secret) => edit({ clear_client_secret, client_secret: "" })}
				/>
			) : null}
			<TextField
				label="Scopes"
				name="provider-scopes"
				autoComplete="off"
				hint="Separated by spaces. Leave empty for the defaults."
				value={state.scopes}
				onChange={(event) => edit({ scopes: event.target.value })}
			/>
			<TextField
				label="Username claim"
				name="provider-username-claim"
				autoComplete="off"
				hint="Leave empty for the default."
				value={state.username_claim}
				onChange={(event) => edit({ username_claim: event.target.value })}
			/>
			<TextField
				label="Groups claim"
				name="provider-groups-claim"
				autoComplete="off"
				hint="The token claim that lists the person's groups, used by the role mapping below."
				value={state.groups_claim}
				onChange={(event) => edit({ groups_claim: event.target.value })}
			/>
			<fieldset className={classes.banner}>
				<legend>Group to role mapping</legend>
				{state.role_mappings.length === 0 ? <p className={classes.hint}>No groups are mapped. Roles given by hand stay as they are.</p> : null}
				{state.role_mappings.map((mapping, index) => (
					// Rows have no stable id and are only appended or removed, so the index is the identity.
					// biome-ignore lint/suspicious/noArrayIndexKey: see above
					<div key={index} className={classes.row}>
						<TextField
							label={`Group ${index + 1}`}
							autoComplete="off"
							value={mapping.group}
							onChange={(event) => setMapping(index, { group: event.target.value })}
						/>
						<Select
							label={`Role for group ${index + 1}`}
							options={roleOptions}
							value={mapping.role_id}
							placeholder="Choose a role"
							onValueChange={(role_id) => setMapping(index, { role_id })}
						/>
						<Button intent="error" onClick={() => edit({ role_mappings: state.role_mappings.filter((_, i) => i !== index) })}>
							Remove
						</Button>
					</div>
				))}
				<Button onClick={() => edit({ role_mappings: [...state.role_mappings, { group: "", role_id: "" }] })}>Add mapping</Button>
			</fieldset>
			<Switch
				label="Create accounts for new people with a verified email"
				checked={state.allow_auto_provision}
				onCheckedChange={(allow_auto_provision) => edit({ allow_auto_provision })}
			/>
			{supportsMfa ? (
				<Switch
					label="Trust this provider's second factor"
					checked={state.satisfies_mfa}
					onCheckedChange={(satisfies_mfa) => edit({ satisfies_mfa })}
				/>
			) : null}
			{save.isError ? (
				<p role="alert" className={classes.alert}>
					{save.error instanceof ApiError ? save.error.message : "Could not reach the server. Try again."}
				</p>
			) : null}
			<div className={classes.actions}>
				<Button type="submit" variant="filled" pending={save.isPending} disabled={!valid}>
					{creating ? "Add provider" : "Save provider"}
				</Button>
				<Button onClick={onDone}>Cancel</Button>
			</div>
		</form>
	);
}
