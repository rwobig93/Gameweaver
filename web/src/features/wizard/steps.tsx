import { type ReactNode, useId, useState } from "react";
import { MdAutorenew } from "react-icons/md";
import { KeyValueList } from "@/components/data";
import { Stack } from "@/components/layout";
import { SystemList } from "@/components/status";
import { Button, Checkbox, GameArt, IconButton, RadioGroup, Select, Switch, Text, TextField } from "@/components/ui";
import { UNTESTED_EXPLANATION, UntestedBadge, useUntestedEntries } from "@/features/games/Untested";
import { type TextRule, textRuleIssue } from "@/features/servers/textRule";
import { ValueNote } from "@/features/servers/ValueNote";
import type { CreateOptions, GameView, PasswordName, PortRole, ProfileSummary } from "./api";
import { HostPicker } from "./HostPicker";
import { PortPreview } from "./PortPreview";
import { SecretField } from "./SecretField";
import { type FieldErrors, PORT_ROLES, STEP_LABELS, type StepId, settingKey, type WizardValues } from "./schema";
import classes from "./Wizard.module.css";

export interface StepProps {
	values: WizardValues;
	errors: FieldErrors;
	/** Merge a change into the values. */
	change: (patch: Partial<WizardValues>) => void;
	/** Mark a field as visited so its error shows. */
	blur: (field: string) => void;
}

export interface GameStepProps extends StepProps {
	games: readonly GameView[];
}

/** Searchable list of games with the operating systems each supports. */
export function GameStep({ values, errors, change, games }: GameStepProps) {
	const [search, setSearch] = useState("");
	const untested = useUntestedEntries();
	const isUntested = (game: GameView) => game.catalog_entry_id !== null && untested.has(game.catalog_entry_id);
	const needle = search.trim().toLowerCase();
	const shown = needle ? games.filter((game) => game.name.toLowerCase().includes(needle)) : games;
	return (
		<Stack>
			<TextField label="Search games" type="search" value={search} onChange={(event) => setSearch(event.target.value)} autoComplete="off" />
			{shown.some(isUntested) ? (
				<Text tone="muted" size="sm">
					{UNTESTED_EXPLANATION}
				</Text>
			) : null}
			<RadioGroup
				label="Game"
				className={classes.games}
				hideLabel
				variant="cards"
				error={errors.gameId}
				value={values.gameId}
				onChange={(gameId) =>
					change({ gameId, hostId: "", sharedProfileId: "", eulaAccepted: false, maxPlayers: "", memoryMinMb: "", memoryMaxMb: "", variables: {} })
				}
				options={shown.map((game) => ({
					value: game.id,
					label: (
						<span className={classes.gameOption}>
							<span className={classes.cover}>
								<GameArt kind="cover" src={game.cover_image.url} lazy />
							</span>
							<span className={classes.choiceLabel}>
								{game.name} <SystemList game={game} /> {isUntested(game) ? <UntestedBadge /> : null}
							</span>
						</span>
					),
				}))}
			/>
			{shown.length === 0 ? <Text tone="muted">No game matches your search.</Text> : null}
		</Stack>
	);
}

export interface HostStepProps extends StepProps {
	options: CreateOptions | undefined;
	game: GameView | undefined;
}

export function HostStep({ values, errors, change, options, game }: HostStepProps) {
	const errorId = useId();
	return (
		<Stack>
			{options && options.hosts.length === 0 ? (
				<Text tone="muted">No host is available to you. Ask an admin for access to a host.</Text>
			) : (
				<HostPicker
					game={game}
					hosts={options?.hosts ?? []}
					currencyName={options?.currency?.name}
					value={values.hostId}
					errorId={errorId}
					error={errors.hostId}
					onValueChange={(hostId) => {
						change({ hostId });
					}}
				/>
			)}
		</Stack>
	);
}

const DEFAULT_PROFILE = "default";

export interface SettingsStepProps extends StepProps {
	options: CreateOptions | undefined;
	profiles: readonly ProfileSummary[];
}

/** Shared profile to inherit and the settings the game's definition uses; the advanced ones are collapsed. */
export function SettingsStep({ values, errors, change, blur, options, profiles }: SettingsStepProps) {
	const settings = options?.settings ?? [];
	const variables = options?.variables ?? [];
	const setVariable = (name: string, value: string) => change({ variables: { ...values.variables, [name]: value } });
	const basic = settings.filter((setting) => !setting.advanced);
	const advanced = settings.filter((setting) => setting.advanced);
	const field = (setting: (typeof settings)[number]) => {
		const key = settingKey(setting.name);
		return (
			<TextField
				key={setting.name}
				label={setting.unit ? `${setting.label} (${setting.unit})` : setting.label}
				inputMode="numeric"
				autoComplete="off"
				value={values[key]}
				required={setting.required}
				error={errors[key]}
				hint={`Between ${setting.min} and ${setting.max}${setting.required ? "" : `. Leave empty for ${setting.game_default ?? "none"}`}`}
				onChange={(event) => change({ [key]: event.target.value })}
				onBlur={() => blur(key)}
			/>
		);
	};
	return (
		<Stack>
			<div>
				<Select
					label="Shared profile"
					showLabel
					value={values.sharedProfileId || DEFAULT_PROFILE}
					onValueChange={(id) => change({ sharedProfileId: id === DEFAULT_PROFILE ? "" : id })}
					options={[{ value: DEFAULT_PROFILE, label: "Game default" }, ...profiles.map((profile) => ({ value: profile.id, label: profile.name }))]}
				/>
			</div>
			{variables.map(({ name, label, choices, help, url }) => {
				const key = `variables.${name}`;
				const shared = { label, value: values.variables[name] ?? "", error: errors[key] };
				return (
					<Stack key={name} gap="sm">
						{choices.length > 0 ? (
							<Select
								{...shared}
								showLabel
								placeholder="Choose a value"
								options={choices.map((choice) => ({ value: choice, label: choice }))}
								onValueChange={(value) => setVariable(name, value)}
							/>
						) : (
							<TextField
								{...shared}
								required
								autoComplete="off"
								spellCheck={false}
								onChange={(event) => setVariable(name, event.target.value)}
								onBlur={() => blur(key)}
							/>
						)}
						<ValueNote help={help} url={url} />
					</Stack>
				);
			})}
			{basic.map(field)}
			{advanced.length > 0 ? (
				<details className={classes.advanced} open={advanced.some((setting) => errors[settingKey(setting.name)])}>
					<summary>Advanced</summary>
					<Stack>{advanced.map(field)}</Stack>
				</details>
			) : null}
			{settings.length === 0 && variables.length === 0 && profiles.length === 0 ? <Text tone="muted">This game needs no extra settings.</Text> : null}
		</Stack>
	);
}

const RANDOM_WORDS = ["Amber", "Basalt", "Cedar", "Delta", "Ember", "Flint", "Granite", "Harbor", "Iron", "Juniper"];

function randomName(rule: TextRule | null | undefined): string {
	const bytes = crypto.getRandomValues(new Uint8Array(2));
	const word = RANDOM_WORDS[(bytes[0] ?? 0) % RANDOM_WORDS.length];
	const number = String(bytes[1] ?? 0).padStart(3, "0");
	const name = `${word}-${number}`;
	return textRuleIssue(rule, name) ? `${word}${number}`.slice(0, rule?.max_length ?? undefined) : name;
}

/** The rule of the game in words, before anything breaks it. */
function ruleHint(rule: TextRule | null | undefined): string | undefined {
	return rule ? `The game takes ${rule.text}` : undefined;
}

export interface AccessStepProps extends StepProps {
	options: CreateOptions | undefined;
	optionsLoading: boolean;
}

export function AccessStep({ values, errors, change, blur, options, optionsLoading }: AccessStepProps) {
	const preview = options?.ports ?? null;
	const roles = preview?.ports.map((port) => port.role) ?? [];
	const passwordOption = (kind: PasswordName) => options?.passwords.find((password) => password.kind === kind);
	const passwordHint = (kind: PasswordName, otherwise: string) =>
		[emptyHint(kind, otherwise), ruleHint(passwordOption(kind)?.rule)].filter(Boolean).join(". ");
	const emptyHint = (kind: PasswordName, otherwise: string) => {
		const option = passwordOption(kind);
		if (option?.generated) {
			return "Leave empty to have one generated. The server page shows it";
		}
		return option?.required ? "The game does not start without it" : otherwise;
	};
	const passwordNote = (kind: PasswordName) => {
		const option = passwordOption(kind);
		return option ? <ValueNote help={option.help} url={option.url} /> : null;
	};
	const labelOf = (kind: PasswordName, otherwise: string) => passwordOption(kind)?.label ?? otherwise;
	const setPort = (role: PortRole, text: string) => change({ ports: { ...values.ports, [role]: text } });
	return (
		<Stack>
			<TextField
				label="Server name"
				value={values.name}
				required
				maxLength={128}
				autoComplete="off"
				error={errors.name}
				hint={ruleHint(options?.name?.rule)}
				onChange={(event) => change({ name: event.target.value })}
				onBlur={() => blur("name")}
				adornment={
					<IconButton label="Generate a server name" intent="neutral" onClick={() => change({ name: randomName(options?.name?.rule) })}>
						<MdAutorenew />
					</IconButton>
				}
			/>
			{options?.name ? <ValueNote help={options.name.help} url={options.name.url} /> : null}
			<SecretField
				label={labelOf("password", "Join password")}
				value={values.password}
				onValueChange={(password) => change({ password })}
				onBlur={() => blur("password")}
				error={errors.password}
				rule={passwordOption("password")?.rule}
				hint={passwordHint("password", "Leave empty for none")}
			/>
			{passwordNote("password")}
			<SecretField
				label={labelOf("admin_password", "Admin password")}
				value={values.adminPassword}
				onValueChange={(adminPassword) => change({ adminPassword })}
				onBlur={() => blur("adminPassword")}
				error={errors.adminPassword}
				rule={passwordOption("admin_password")?.rule}
				hint={passwordHint("admin_password", "Leave empty for none")}
			/>
			{passwordNote("admin_password")}
			<SecretField
				label={labelOf("rcon_password", "RCON password")}
				value={values.rconPassword}
				onValueChange={(rconPassword) => change({ rconPassword })}
				onBlur={() => blur("rconPassword")}
				error={errors.rconPassword}
				rule={passwordOption("rcon_password")?.rule}
				hint={passwordHint("rcon_password", "Leave empty to have one generated")}
			/>
			{passwordNote("rcon_password")}
			{passwordOption("game_token") ? (
				<TextField
					label={labelOf("game_token", "Game token")}
					type="password"
					value={values.gameToken}
					autoComplete="off"
					spellCheck={false}
					error={errors.gameToken}
					hint={passwordHint("game_token", "Leave empty for none")}
					onChange={(event) => change({ gameToken: event.target.value })}
					onBlur={() => blur("gameToken")}
				/>
			) : null}
			{passwordNote("game_token")}
			<Text tone="muted" size="sm">
				Passwords are sent once when the server is created and are never kept in this browser. After a refresh, enter them again.
			</Text>
			<Switch label="Private (hide from users without access)" checked={values.isPrivate} onCheckedChange={(isPrivate) => change({ isPrivate })} />
			<RadioGroup
				label="Ports"
				variant="cards"
				value={values.portMode}
				onChange={(mode) =>
					mode === "auto"
						? change({ portMode: "auto" })
						: change({
								portMode: "manual",
								ports: Object.fromEntries(
									PORT_ROLES.map((role) => [role, values.ports[role] || String(preview?.ports.find((p) => p.role === role)?.port ?? "")]),
								) as WizardValues["ports"],
							})
				}
				options={[
					{ value: "auto", label: "Assign free ports automatically" },
					{ value: "manual", label: "Choose the ports" },
				]}
			/>
			{values.portMode === "auto" ? (
				<PortPreview preview={preview} loading={optionsLoading} />
			) : (
				<div className={classes.portGrid}>
					{roles.map((role) => (
						<TextField
							key={role}
							label={`${role === "rcon" ? "RCON" : role[0]?.toUpperCase() + role.slice(1)} port`}
							inputMode="numeric"
							autoComplete="off"
							value={values.ports[role]}
							error={errors[`ports.${role}`]}
							onChange={(event) => setPort(role, event.target.value)}
							onBlur={() => blur(`ports.${role}`)}
						/>
					))}
				</div>
			)}
		</Stack>
	);
}

export interface ReviewStepProps extends StepProps {
	options: CreateOptions | undefined;
	game: GameView | undefined;
	profileName: string;
	hostName: string;
	edit: (step: StepId) => void;
}

export function ReviewStep({ values, errors, change, options, game, profileName, hostName, edit }: ReviewStepProps) {
	const eula = options?.acceptances.find((a) => a.kind === "eula" && a.required);
	const settings = options?.settings ?? [];
	const labelOf = (kind: PasswordName, otherwise: string) => options?.passwords.find((password) => password.kind === kind)?.label ?? otherwise;
	const unset = (kind: PasswordName) => (options?.passwords.some((password) => password.kind === kind && password.generated) ? "Generated" : "None");
	const row = (label: string, value: ReactNode, step: StepId) => ({
		label,
		value: (
			<span className={classes.summaryValue}>
				<span>{value}</span>
				<Button intent="neutral" variant="text" onClick={() => edit(step)} aria-label={`Edit ${STEP_LABELS[step].toLowerCase()}: ${label}`}>
					Edit
				</Button>
			</span>
		),
	});
	const licenseUrl = eula?.url?.startsWith("https://") ? eula.url : "";
	return (
		<Stack>
			<KeyValueList
				items={[
					row(
						"Game",
						game ? (
							<>
								{game.name} <SystemList game={game} />
							</>
						) : (
							""
						),
						"game",
					),
					row("Host", hostName, "host"),
					row("Profile", profileName, "settings"),
					...(options?.variables ?? []).map(({ name, label }) => row(label, values.variables[name] || "None", "settings")),
					...settings.map((setting) => row(setting.label, values[settingKey(setting.name)] || "None", "settings")),
					row("Name", values.name.trim(), "access"),
					row(labelOf("password", "Join password"), values.password ? "Set" : unset("password"), "access"),
					row(labelOf("admin_password", "Admin password"), values.adminPassword ? "Set" : unset("admin_password"), "access"),
					row(labelOf("rcon_password", "RCON password"), values.rconPassword ? "Set" : "Generated", "access"),
					...(options?.passwords.some((password) => password.kind === "game_token")
						? [row(labelOf("game_token", "Game token"), values.gameToken ? "Set" : "None", "access")]
						: []),
					row("Private", values.isPrivate ? "Yes" : "No", "access"),
					row(
						"Ports",
						values.portMode === "auto"
							? "Automatic"
							: PORT_ROLES.filter((role) => values.ports[role])
									.map((role) => `${role} ${values.ports[role]}`)
									.join(", "),
						"access",
					),
				]}
			/>
			{eula ? (
				<Stack gap="sm">
					{licenseUrl ? (
						<a href={licenseUrl} target="_blank" rel="noopener noreferrer">
							Read the license agreement of {game?.name ?? "this game"} (opens in a new tab)
						</a>
					) : null}
					<Checkbox
						label={`I accept the end user license agreement of ${game?.name ?? "this game"}`}
						checked={values.eulaAccepted}
						error={errors.eulaAccepted}
						onCheckedChange={(eulaAccepted) => change({ eulaAccepted })}
					/>
				</Stack>
			) : null}
		</Stack>
	);
}
