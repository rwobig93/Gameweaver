import { useMutation, useQuery } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { MdCheckCircle, MdError, MdSkipNext } from "react-icons/md";
import { FilterItem, useHiddenChanges } from "@/components/filter";
import { Stack } from "@/components/layout";
import { Alert, Button, ErrorState, FormRow, PasswordField, Select, type SelectOption, Skeleton, Switch, Text, TextArea, TextField } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { type SmtpSettings, type SmtpValues, smtpApi, stageLabel, type TestResponse, type TlsMode, type ValidateResponse } from "./api";
import classes from "./SmtpSettingsForm.module.css";

const TLS_OPTIONS: SelectOption[] = [
	{ value: "starttls", label: "STARTTLS (usually port 587)" },
	{ value: "implicit", label: "Implicit TLS (usually port 465)" },
	{ value: "insecure_plain", label: "No encryption (trusted network only)" },
];

export interface SmtpSettingsFormProps {
	/** Address the test message goes to until the admin edits it. */
	defaultRecipient: string;
	/** Reports whether the current values are proven by a delivered test message; edits reset it to false. */
	onVerifiedChange?: (verified: boolean) => void;
	/** `outlined` where the page around the form has its own filled button. */
	saveVariant?: "filled" | "outlined";
}

/** The `smtp.*` settings with a connection check per stage and a test message; shared by first-run setup and the admin settings page. */
export function SmtpSettingsForm({ defaultRecipient, onVerifiedChange, saveVariant = "filled" }: SmtpSettingsFormProps) {
	const settings = useQuery({ queryKey: queryKeys.smtp.settings(), queryFn: () => smtpApi.load(), retry: false, staleTime: 0, gcTime: 0 });
	if (settings.isPending) {
		return <Skeleton shape="block" />;
	}
	if (settings.isError) {
		const requestId = settings.error instanceof ApiError ? settings.error.requestId : "";
		return (
			<ErrorState
				message={settings.error instanceof ApiError ? settings.error.message : "Could not load the email settings"}
				{...(requestId ? { requestId } : {})}
				onRetry={() => void settings.refetch()}
			/>
		);
	}
	return (
		<SmtpFields
			settings={settings.data}
			defaultRecipient={defaultRecipient}
			saveVariant={saveVariant}
			{...(onVerifiedChange ? { onVerifiedChange } : {})}
		/>
	);
}

interface SmtpFieldsProps extends SmtpSettingsFormProps {
	settings: SmtpSettings;
}

function changedValues(base: SmtpValues, values: SmtpValues, password: string, locked: ReadonlySet<string>): Record<string, string | number | boolean> {
	const changes: Record<string, string | number | boolean> = {};
	const keys = ["host", "tls_mode", "username", "from_address", "from_name", "ca_certificate", "trust_all_certificates"] as const;
	for (const key of keys) {
		if (values[key] !== base[key] && !locked.has(key)) {
			changes[key] = values[key];
		}
	}
	const port = Number.parseInt(values.port, 10);
	if (values.port !== base.port && Number.isInteger(port) && !locked.has("port")) {
		changes.port = port;
	}
	if (password !== "" && !locked.has("password")) {
		changes.password = password;
	}
	return changes;
}

function errorText(error: unknown): string {
	return error instanceof ApiError ? error.message : "Could not reach the server. Try again.";
}

function SmtpFields({ settings, defaultRecipient, onVerifiedChange, saveVariant = "filled" }: SmtpFieldsProps) {
	const [base, setBase] = useState(settings.values);
	const [values, setValues] = useState(settings.values);
	const [password, setPassword] = useState("");
	const [passwordSet, setPasswordSet] = useState(settings.passwordSet);
	const [recipient, setRecipient] = useState(defaultRecipient);
	const [check, setCheck] = useState<ValidateResponse | null>(null);
	const [sent, setSent] = useState<TestResponse | null>(null);
	const { locked } = settings;

	const edit = (patch: Partial<SmtpValues>): void => {
		save.reset();
		setValues((current) => ({ ...current, ...patch }));
		setCheck(null);
		setSent(null);
		onVerifiedChange?.(false);
	};

	const validate = useMutation({
		mutationFn: () => smtpApi.validate(values, password),
		onSuccess: setCheck,
		onError: () => undefined,
	});

	const changes = changedValues(base, values, password, locked);
	const dirty = Object.keys(changes).length > 0;

	const persist = async (): Promise<void> => {
		if (!dirty) {
			return;
		}
		await smtpApi.save(changes);
		setBase(values);
		if (changes.password !== undefined) {
			setPasswordSet(true);
			setPassword("");
		}
		void queryClient.invalidateQueries({ queryKey: queryKeys.smtp.settings() });
	};

	const save = useMutation({
		mutationFn: persist,
		onError: () => undefined,
	});

	const sendTest = useMutation({
		mutationFn: async () => {
			await persist();
			return smtpApi.sendTest(recipient);
		},
		onSuccess: (result) => {
			setSent(result);
			onVerifiedChange?.(result.ok);
		},
		onError: () => undefined,
	});

	const field = (key: string): { disabled: boolean } => ({ disabled: locked.has(key) });
	const hiddenChanges = useHiddenChanges();
	const edited = (...keys: (keyof SmtpValues)[]): boolean => keys.some((key) => values[key] !== base[key]);

	return (
		<div className={classes.form}>
			<FilterItem terms={["SMTP server", "smtp.host", values.host]} changed={edited("host")}>
				<TextField
					label="SMTP server"
					name="smtp-host"
					autoComplete="off"
					required
					value={values.host}
					onChange={(event) => edit({ host: event.target.value })}
					{...field("host")}
				/>
			</FilterItem>
			<FilterItem
				terms={[
					"Port",
					"smtp.port",
					values.port,
					"Encryption",
					"smtp.tls_mode",
					values.tls_mode,
					TLS_OPTIONS.find((o) => o.value === values.tls_mode)?.label,
				]}
				changed={edited("port", "tls_mode")}
			>
				<FormRow>
					<TextField
						label="Port"
						name="smtp-port"
						inputMode="numeric"
						autoComplete="off"
						value={values.port}
						onChange={(event) => edit({ port: event.target.value })}
						{...field("port")}
					/>
					<Select
						label="Encryption"
						showLabel
						options={TLS_OPTIONS}
						value={values.tls_mode}
						onValueChange={(mode) => edit({ tls_mode: mode as TlsMode })}
						disabled={locked.has("tls_mode")}
					/>
				</FormRow>
			</FilterItem>
			<FilterItem terms={["Username", "smtp.username", "Leave empty when the server needs no sign-in.", values.username]} changed={edited("username")}>
				<TextField
					label="Username"
					name="smtp-username"
					autoComplete="off"
					hint="Leave empty when the server needs no sign-in."
					value={values.username}
					onChange={(event) => edit({ username: event.target.value })}
					{...field("username")}
				/>
			</FilterItem>
			<FilterItem
				terms={["Password", "smtp.password", passwordSet ? "A password is saved. Leave this empty to keep it." : null]}
				changed={password !== ""}
			>
				<PasswordField
					label="Password"
					name="smtp-password"
					autoComplete="new-password"
					hint={passwordSet ? "A password is saved. Leave this empty to keep it." : undefined}
					value={password}
					onValueChange={(value) => {
						setPassword(value);
						setCheck(null);
						setSent(null);
						onVerifiedChange?.(false);
					}}
					{...field("password")}
				/>
			</FilterItem>
			<FilterItem
				terms={["From address", "smtp.from_address", values.from_address, "From name", "smtp.from_name", values.from_name]}
				changed={edited("from_address", "from_name")}
			>
				<FormRow>
					<TextField
						label="From address"
						name="smtp-from-address"
						type="email"
						autoComplete="off"
						required
						value={values.from_address}
						onChange={(event) => edit({ from_address: event.target.value })}
						{...field("from_address")}
					/>
					<TextField
						label="From name"
						name="smtp-from-name"
						autoComplete="off"
						value={values.from_name}
						onChange={(event) => edit({ from_name: event.target.value })}
						{...field("from_name")}
					/>
				</FormRow>
			</FilterItem>
			<FilterItem
				terms={[
					"Relay CA certificate (optional)",
					"smtp.ca_certificate",
					"For a relay with a private or self-signed certificate. Paste the CA certificate in PEM form; a private key is refused.",
					values.ca_certificate,
				]}
				changed={edited("ca_certificate")}
			>
				<TextArea
					label="Relay CA certificate (optional)"
					hint="For a relay with a private or self-signed certificate. Paste the CA certificate in PEM form; a private key is refused."
					mono
					spellCheck={false}
					autoComplete="off"
					value={values.ca_certificate}
					disabled={locked.has("ca_certificate")}
					onChange={(event) => edit({ ca_certificate: event.target.value })}
				/>
			</FilterItem>
			<FilterItem
				className={classes.trust}
				terms={[
					"Trust all certificates (no verification)",
					"smtp.trust_all_certificates",
					"Trusting all certificates means the relay's certificate and name are not checked",
					values.trust_all_certificates ? "on" : "off",
				]}
				changed={edited("trust_all_certificates")}
			>
				<Switch
					label="Trust all certificates (no verification)"
					checked={values.trust_all_certificates}
					disabled={locked.has("trust_all_certificates")}
					onCheckedChange={(checked) => edit({ trust_all_certificates: checked })}
				/>
				<Alert tone="warning" role="note">
					Trusting all certificates means the relay's certificate and name are not checked. The connection is encrypted, but anyone on the path can
					pretend to be the relay. Prefer pasting its CA certificate above.
				</Alert>
			</FilterItem>

			<Stack direction="row" gap="sm">
				<Button variant={saveVariant} pending={save.isPending} disabled={!dirty} onClick={() => save.mutate()}>
					Save
				</Button>
				<Button intent="neutral" pending={validate.isPending} disabled={values.host.trim() === ""} onClick={() => validate.mutate()}>
					Validate
				</Button>
				{hiddenChanges > 0 ? (
					<Text as="span" tone="muted">
						Unsaved changes, {hiddenChanges} hidden
					</Text>
				) : null}
			</Stack>
			{save.isError ? (
				<FilterItem terms={null} error>
					<Alert tone="error">{errorText(save.error)}</Alert>
				</FilterItem>
			) : null}
			{save.isSuccess && !dirty ? (
				<Text role="status" tone="success">
					Saved.
				</Text>
			) : null}
			{validate.isError ? <Alert tone="error">{errorText(validate.error)}</Alert> : null}
			{check ? <StageList result={check} /> : null}

			<FilterItem terms={["Send test email to", recipient]}>
				<FormRow
					actions={
						<Button
							pending={sendTest.isPending}
							disabled={recipient.trim() === "" || values.host.trim() === "" || values.from_address.trim() === ""}
							onClick={() => sendTest.mutate()}
						>
							Send test email
						</Button>
					}
				>
					<TextField
						label="Send test email to"
						name="smtp-test-recipient"
						type="email"
						autoComplete="email"
						value={recipient}
						onChange={(event) => setRecipient(event.target.value)}
					/>
				</FormRow>
			</FilterItem>
			{sendTest.isError ? <Alert tone="error">{errorText(sendTest.error)}</Alert> : null}
			{sent ? <SendResult result={sent} /> : null}
		</div>
	);
}

function StageList({ result }: { result: ValidateResponse }) {
	return (
		<div>
			<ol className={classes.stages} aria-label="Connection check">
				{result.stages.map((stage) => (
					<li key={stage.stage} className={classes.stage}>
						<StageIcon outcome={stage.outcome} />
						<span>
							<strong>{stageLabel(stage.stage)}</strong>: {stage.outcome === "ok" ? "passed" : stage.outcome === "failed" ? "failed" : "skipped"}.{" "}
							{stage.message}
						</span>
					</li>
				))}
			</ol>
			{result.certificate_verification_off ? (
				<Alert tone="warning" role="note">
					These values trust all certificates, so the relay was not verified.
				</Alert>
			) : null}
		</div>
	);
}

function StageIcon({ outcome }: { outcome: ValidateResponse["stages"][number]["outcome"] }): ReactNode {
	if (outcome === "ok") {
		return <MdCheckCircle aria-hidden="true" className={classes.ok} />;
	}
	return outcome === "failed" ? <MdError aria-hidden="true" className={classes.failed} /> : <MdSkipNext aria-hidden="true" className={classes.skipped} />;
}

function SendResult({ result }: { result: TestResponse }) {
	return result.ok ? (
		<Alert tone="success">
			The test email was accepted by the server{result.server_response ? ` (${result.server_response})` : ""}. Check the inbox to be sure it arrived.
		</Alert>
	) : (
		<Alert tone="error">The test email was not sent: {result.message}</Alert>
	);
}
