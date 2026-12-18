import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, CopyButton, ErrorState, PasswordField, Spinner, Switch, TextField } from "@/components/ui";
import { MFA_ENROLL_PATH, sessionClient } from "@/features/shell";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import classes from "./AuthPage.module.css";
import { accountErrorMessage, authApi, type Enrollment, REAUTH_REQUIRED_CODE } from "./api";
import enrollClasses from "./MfaEnroll.module.css";
import { safeProviderUrl } from "./providerRedirect";

export interface MfaEnrollProps {
	/** Already validated with `cleanReturnTo`. */
	returnTo: string;
}

const RECOVERY_FILE = "gameweaver-recovery-codes.txt";

/** The QR code as an image source; an image document runs no script and needs no inline style. */
export function qrImageSource(svg: string): string {
	return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function requestIdOf(error: unknown): { requestId?: string } {
	return error instanceof ApiError && error.requestId ? { requestId: error.requestId } : {};
}

function groupKey(secret: string): string {
	return secret.replace(/(.{4})/g, "$1 ").trim();
}

/** Sets up an authenticator app: confirm the password, scan, confirm a code, then keep the recovery codes the server shows once. */
export function MfaEnroll({ returnTo }: MfaEnrollProps) {
	const router = useRouter();
	const queryClient = useQueryClient();
	const status = useQuery({ queryKey: queryKeys.mfa.status(), queryFn: () => authApi.mfaStatus(), retry: false });
	const [password, setPassword] = useState("");
	const [enrollment, setEnrollment] = useState<Enrollment | null>(null);
	const [needsReauth, setNeedsReauth] = useState(false);
	const [code, setCode] = useState("");
	const [recoveryCodes, setRecoveryCodes] = useState<string[] | null>(null);
	const [saved, setSaved] = useState(false);

	const begin = useMutation({
		mutationFn: (current: string | null) => authApi.beginEnrollment(current),
		onSuccess: (view) => {
			setNeedsReauth(false);
			setPassword("");
			setEnrollment(view);
		},
		onError: (error) => {
			setPassword("");
			setNeedsReauth(error instanceof ApiError && error.code === REAUTH_REQUIRED_CODE);
		},
	});

	const confirm = useMutation({
		mutationFn: () => authApi.confirmEnrollment(code.trim()),
		onSuccess: (codes) => {
			setEnrollment(null);
			setCode("");
			setRecoveryCodes(codes);
			sessionClient.invalidate();
			void queryClient.invalidateQueries({ queryKey: queryKeys.mfa.status() });
		},
		onError: () => setCode(""),
	});

	const finish = (): void => {
		setRecoveryCodes(null);
		router.history.replace(returnTo);
	};

	if (recoveryCodes) {
		return <RecoveryCodes codes={recoveryCodes} saved={saved} onSavedChange={setSaved} onContinue={finish} />;
	}

	if (status.isPending) {
		return (
			<p className={classes.muted} role="status">
				<Spinner /> Loading
			</p>
		);
	}
	if (status.isError) {
		return <ErrorState message={accountErrorMessage(status.error)} {...requestIdOf(status.error)} onRetry={() => void status.refetch()} />;
	}
	if (status.data.enabled && !enrollment) {
		return (
			<>
				<p className={classes.muted}>Two-factor authentication is already on for this account.</p>
				<div>
					<Button variant="filled" onClick={finish}>
						Continue
					</Button>
				</div>
			</>
		);
	}

	if (enrollment) {
		const submitCode = (event: FormEvent): void => {
			event.preventDefault();
			if (code.trim() !== "" && !confirm.isPending) {
				confirm.mutate();
			}
		};
		return (
			<form className={classes.form} onSubmit={submitCode} noValidate>
				<p className={classes.muted}>
					Scan the QR code with an authenticator app, or type the key in by hand. Then enter the six-digit code the app shows.
				</p>
				<img className={enrollClasses.qr} src={qrImageSource(enrollment.qr_svg)} alt="QR code for your authenticator app" width={200} height={200} />
				<div className={enrollClasses.key}>
					<span className={enrollClasses.keyLabel}>Setup key</span>
					<code>{groupKey(enrollment.secret)}</code>
					<CopyButton text={enrollment.secret} label="Copy setup key" />
				</div>
				{confirm.isError ? (
					<p role="alert" className={classes.alert}>
						{accountErrorMessage(confirm.error)}
					</p>
				) : null}
				<TextField
					label="Code from the app"
					name="one-time-code"
					autoComplete="one-time-code"
					inputMode="numeric"
					autoCapitalize="off"
					spellCheck={false}
					required
					value={code}
					onChange={(event) => setCode(event.target.value)}
				/>
				<Button type="submit" variant="filled" pending={confirm.isPending} disabled={code.trim() === ""}>
					Turn on two-factor authentication
				</Button>
			</form>
		);
	}

	const submitPassword = (event: FormEvent): void => {
		event.preventDefault();
		if (password !== "" && !begin.isPending) {
			begin.mutate(password);
		}
	};

	return (
		<>
			<form className={classes.form} onSubmit={submitPassword} noValidate>
				<p className={classes.muted}>Confirm your current password before you set up an authenticator app.</p>
				{begin.isError && !needsReauth ? (
					<p role="alert" className={classes.alert}>
						{accountErrorMessage(begin.error)}
					</p>
				) : null}
				<PasswordField
					label="Current password"
					name="current-password"
					autoComplete="current-password"
					required
					value={password}
					onValueChange={setPassword}
				/>
				<Button type="submit" variant="filled" pending={begin.isPending && password !== ""} disabled={password === ""}>
					Continue
				</Button>
			</form>
			{needsReauth ? (
				<ProviderReauth returnTo={returnTo} />
			) : (
				<div>
					<Button intent="secondary" onClick={() => begin.mutate(null)} disabled={begin.isPending}>
						My account has no password
					</Button>
				</div>
			)}
		</>
	);
}

interface RecoveryCodesProps {
	codes: readonly string[];
	saved: boolean;
	onSavedChange: (saved: boolean) => void;
	onContinue: () => void;
}

/** Shown once after confirming; the codes live in component state only and are gone when the page is left. */
function RecoveryCodes({ codes, saved, onSavedChange, onContinue }: RecoveryCodesProps) {
	const text = `${codes.join("\n")}\n`;
	return (
		<>
			<p className={classes.muted}>
				Two-factor authentication is on. Save these recovery codes now: each works once if you lose your authenticator, and they are not shown again.
			</p>
			<ul className={enrollClasses.codes} aria-label="Recovery codes">
				{codes.map((value) => (
					<li key={value}>
						<code>{value}</code>
					</li>
				))}
			</ul>
			<div className={enrollClasses.actions}>
				<CopyButton text={text} label="Copy recovery codes" />
				<a className={enrollClasses.download} href={`data:text/plain;charset=utf-8,${encodeURIComponent(text)}`} download={RECOVERY_FILE}>
					Download recovery codes
				</a>
			</div>
			<Switch label="I have saved these codes" checked={saved} onCheckedChange={onSavedChange} />
			<Button variant="filled" disabled={!saved} onClick={onContinue}>
				Continue
			</Button>
		</>
	);
}

/** An account without a password proves itself at its provider (or by signing in again) and then retries within five minutes. */
function ProviderReauth({ returnTo }: { returnTo: string }) {
	const router = useRouter();
	const identities = useQuery({ queryKey: queryKeys.mfa.identities(), queryFn: () => authApi.identities(), retry: false });
	const [error, setError] = useState<string | null>(null);
	const back = `${MFA_ENROLL_PATH}?return_to=${encodeURIComponent(returnTo)}`;

	const confirmAt = async (provider: string): Promise<void> => {
		setError(null);
		try {
			const target = safeProviderUrl(await authApi.reauthRedirect(provider, back));
			if (!target) {
				setError("The provider address is not a secure address, so it was not opened.");
				return;
			}
			window.location.assign(target);
		} catch (failure) {
			setError(accountErrorMessage(failure));
		}
	};

	const signInAgain = async (): Promise<void> => {
		await sessionClient.logout().catch(() => undefined);
		router.history.push(`/login?return_to=${encodeURIComponent(back)}`);
	};

	const linked = identities.data ?? [];
	const supported = linked.filter((identity) => identity.reauth_supported);
	const others = linked.filter((identity) => !identity.reauth_supported);

	return (
		<div className={enrollClasses.reauth}>
			<p role="alert" className={classes.alert}>
				This account has no password. Confirm it is you first, then come back to this page within 5 minutes and continue.
			</p>
			{error ? (
				<p role="alert" className={classes.alert}>
					{error}
				</p>
			) : null}
			{identities.isPending ? <Spinner label="Loading linked providers" /> : null}
			{supported.map((identity) => (
				<Button key={identity.id} variant="filled" onClick={() => void confirmAt(identity.provider)}>
					Confirm at {identity.provider_name}
				</Button>
			))}
			{others.length > 0 ? (
				<Button variant={supported.length > 0 ? "outlined" : "filled"} onClick={() => void signInAgain()}>
					Sign out and sign in again with {others.map((identity) => identity.provider_name).join(" or ")}
				</Button>
			) : null}
		</div>
	);
}
