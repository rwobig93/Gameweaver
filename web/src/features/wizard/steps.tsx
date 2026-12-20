import { useId, useState } from "react";
import { MdAutorenew } from "react-icons/md";
import { Badge, Button, IconButton, Select, Switch, TextField } from "@/components/ui";
import type { CreateOptions, GameView, PortRole, ProfileSummary } from "./api";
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

function FieldError({ id, message }: { id: string; message: string | undefined }) {
	return message ? (
		<p id={id} className={classes.fieldError}>
			{message}
		</p>
	) : null;
}

function osLabel(game: GameView): string[] {
	return [game.supports_linux ? "Linux" : null, game.supports_windows ? "Windows" : null].filter((os): os is string => os !== null);
}

export interface GameStepProps extends StepProps {
	games: readonly GameView[];
}

/** Searchable list of games with the operating systems each supports. */
export function GameStep({ values, errors, change, games }: GameStepProps) {
	const [search, setSearch] = useState("");
	const errorId = useId();
	const needle = search.trim().toLowerCase();
	const shown = needle ? games.filter((game) => game.name.toLowerCase().includes(needle)) : games;
	return (
		<div className={classes.stepBody}>
			<TextField label="Search games" type="search" value={search} onChange={(event) => setSearch(event.target.value)} autoComplete="off" />
			<div
				role="radiogroup"
				aria-label="Game"
				aria-invalid={errors.gameId ? true : undefined}
				aria-describedby={errors.gameId ? errorId : undefined}
				tabIndex={-1}
				className={classes.choices}
			>
				{shown.map((game) => (
					// eslint-disable-next-line jsx-a11y/label-has-associated-control -- the game name sits in nested spans
					<label key={game.id} className={classes.choice}>
						<input
							type="radio"
							name="game"
							value={game.id}
							checked={values.gameId === game.id}
							onChange={() => {
								change({ gameId: game.id, hostId: "", sharedProfileId: "", eulaAccepted: false });
							}}
						/>
						<span className={classes.choiceBody}>
							<span className={classes.choiceTitle}>{game.name}</span>
							<span className={classes.choiceMeta}>
								{osLabel(game).map((os) => (
									<Badge key={os}>{os}</Badge>
								))}
							</span>
						</span>
					</label>
				))}
			</div>
			{shown.length === 0 ? <p className={classes.note}>No game matches your search.</p> : null}
			<FieldError id={errorId} message={errors.gameId} />
		</div>
	);
}

export interface HostStepProps extends StepProps {
	options: CreateOptions | undefined;
}

export function HostStep({ values, errors, change, options }: HostStepProps) {
	const errorId = useId();
	return (
		<div className={classes.stepBody}>
			{options && options.hosts.length === 0 ? (
				<p className={classes.note}>No host is available to you. Ask an admin for access to a host.</p>
			) : (
				<HostPicker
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
			<FieldError id={errorId} message={errors.hostId} />
		</div>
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
				placeholder={String(setting.default)}
				required={setting.required}
				error={errors[key]}
				hint={`Between ${setting.min} and ${setting.max}`}
				onChange={(event) => change({ [key]: event.target.value })}
				onBlur={() => blur(key)}
			/>
		);
	};
	return (
		<div className={classes.stepBody}>
			<div>
				<Select
					label="Shared profile"
					value={values.sharedProfileId || DEFAULT_PROFILE}
					onValueChange={(id) => change({ sharedProfileId: id === DEFAULT_PROFILE ? "" : id })}
					options={[{ value: DEFAULT_PROFILE, label: "Game default" }, ...profiles.map((profile) => ({ value: profile.id, label: profile.name }))]}
				/>
			</div>
			{basic.map(field)}
			{advanced.length > 0 ? (
				<details className={classes.advanced} open={advanced.some((setting) => errors[settingKey(setting.name)])}>
					<summary>Advanced</summary>
					<div className={classes.stepBody}>{advanced.map(field)}</div>
				</details>
			) : null}
			{settings.length === 0 && profiles.length === 0 ? <p className={classes.note}>This game needs no extra settings.</p> : null}
		</div>
	);
}

const RANDOM_WORDS = ["Amber", "Basalt", "Cedar", "Delta", "Ember", "Flint", "Granite", "Harbor", "Iron", "Juniper"];

function randomName(): string {
	const bytes = crypto.getRandomValues(new Uint8Array(2));
	return `${RANDOM_WORDS[(bytes[0] ?? 0) % RANDOM_WORDS.length]}-${String(bytes[1] ?? 0).padStart(3, "0")}`;
}

export interface AccessStepProps extends StepProps {
	options: CreateOptions | undefined;
	optionsLoading: boolean;
}

export function AccessStep({ values, errors, change, blur, options, optionsLoading }: AccessStepProps) {
	const preview = options?.ports ?? null;
	const roles = preview?.ports.map((port) => port.role) ?? [];
	const setPort = (role: PortRole, text: string) => change({ ports: { ...values.ports, [role]: text } });
	return (
		<div className={classes.stepBody}>
			<TextField
				label="Server name"
				value={values.name}
				required
				maxLength={128}
				autoComplete="off"
				error={errors.name}
				onChange={(event) => change({ name: event.target.value })}
				onBlur={() => blur("name")}
				adornment={
					<IconButton label="Generate a server name" intent="secondary" onClick={() => change({ name: randomName() })}>
						<MdAutorenew />
					</IconButton>
				}
			/>
			<SecretField
				label="Join password"
				value={values.password}
				onValueChange={(password) => change({ password })}
				onBlur={() => blur("password")}
				error={errors.password}
				hint="Leave empty for none"
			/>
			<SecretField
				label="Admin password"
				value={values.adminPassword}
				onValueChange={(adminPassword) => change({ adminPassword })}
				onBlur={() => blur("adminPassword")}
				error={errors.adminPassword}
				hint="Leave empty for none"
			/>
			<SecretField
				label="RCON password"
				value={values.rconPassword}
				onValueChange={(rconPassword) => change({ rconPassword })}
				onBlur={() => blur("rconPassword")}
				error={errors.rconPassword}
				hint="Leave empty to have one generated"
			/>
			<p className={classes.note}>
				Passwords are sent once when the server is created and are never kept in this browser. After a refresh, enter them again.
			</p>
			<Switch label="Private (hide from users without access)" checked={values.isPrivate} onCheckedChange={(isPrivate) => change({ isPrivate })} />
			<fieldset className={classes.stepBody}>
				<legend>Ports</legend>
				<label className={classes.checkRow}>
					<input type="radio" name="port-mode" checked={values.portMode === "auto"} onChange={() => change({ portMode: "auto" })} />
					<span>Assign free ports automatically</span>
				</label>
				<label className={classes.checkRow}>
					<input
						type="radio"
						name="port-mode"
						checked={values.portMode === "manual"}
						onChange={() =>
							change({
								portMode: "manual",
								ports: Object.fromEntries(
									PORT_ROLES.map((role) => [role, values.ports[role] || String(preview?.ports.find((p) => p.role === role)?.port ?? "")]),
								) as WizardValues["ports"],
							})
						}
					/>
					<span>Choose the ports</span>
				</label>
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
			</fieldset>
		</div>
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
	const eulaId = useId();
	const eulaRequired = options?.acceptances.some((a) => a.kind === "eula" && a.required) ?? false;
	const settings = options?.settings ?? [];
	const row = (label: string, value: string, step: StepId) => (
		<div className={classes.summaryRow} key={label}>
			<dt>{label}</dt>
			<dd>{value}</dd>
			<Button intent="secondary" onClick={() => edit(step)} aria-label={`Edit ${STEP_LABELS[step].toLowerCase()}: ${label}`}>
				Edit
			</Button>
		</div>
	);
	const storeUrl = game?.store_url.startsWith("https://") ? game.store_url : "";
	return (
		<div className={classes.stepBody}>
			<dl className={classes.summary}>
				{row("Game", game?.name ?? "", "game")}
				{row("Host", hostName, "host")}
				{row("Profile", profileName, "settings")}
				{settings.map((setting) => row(setting.label, values[settingKey(setting.name)] || `${setting.default} (suggested)`, "settings"))}
				{row("Name", values.name.trim(), "access")}
				{row("Join password", values.password ? "Set" : "None", "access")}
				{row("Admin password", values.adminPassword ? "Set" : "None", "access")}
				{row("RCON password", values.rconPassword ? "Set" : "Generated", "access")}
				{row("Private", values.isPrivate ? "Yes" : "No", "access")}
				{row(
					"Ports",
					values.portMode === "auto"
						? "Automatic"
						: PORT_ROLES.filter((role) => values.ports[role])
								.map((role) => `${role} ${values.ports[role]}`)
								.join(", "),
					"access",
				)}
			</dl>
			{eulaRequired ? (
				<div className={classes.stepBody}>
					<label className={classes.checkRow}>
						<input
							type="checkbox"
							checked={values.eulaAccepted}
							aria-invalid={errors.eulaAccepted ? true : undefined}
							aria-describedby={errors.eulaAccepted ? eulaId : undefined}
							onChange={(event) => change({ eulaAccepted: event.target.checked })}
						/>
						<span>I accept the end user licence agreement of {game?.name ?? "this game"}</span>
					</label>
					{storeUrl ? (
						<a href={storeUrl} target="_blank" rel="noopener noreferrer">
							Read about the game (opens in a new tab)
						</a>
					) : null}
					<FieldError id={eulaId} message={errors.eulaAccepted} />
				</div>
			) : null}
		</div>
	);
}
