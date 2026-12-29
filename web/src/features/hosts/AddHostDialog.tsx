import { useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useEffect, useState } from "react";
import { MdAdd } from "react-icons/md";
import { Stack } from "@/components/layout";
import { Alert, Button, CodeBlock, Dialog, DialogClose, Select, Spinner, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { PUBLIC_HOST_NOTE } from "./AllotmentPanel";
import { type HostEnrollmentView, hostsApi } from "./api";
import { formatCountdown } from "./format";
import classes from "./Hosts.module.css";
import { InstallCommand } from "./InstallCommand";
import { InstallSources, OsChoice, type OsKey } from "./InstallSources";
import { WovenInstallFromServer } from "./WovenInstallFromServer";

const DEFAULT_TTL = 30;
const WATCH_INTERVAL_MS = 3000;
const RELEASES_URL = "https://github.com/rwobig93/Gameweaver/releases";

export interface AddHostDialogProps {
	triggerLabel?: string;
	/** `outlined` where the page header already offers the filled button. */
	triggerVariant?: "filled" | "outlined";
	/** Called with the host name once the new Woven has connected. */
	onConnected?: (name: string) => void;
}

interface Created {
	enrollment: HostEnrollmentView;
	/** Hosts that existed before the token was made, so the new one can be told apart. */
	known: ReadonlySet<string>;
}

/**
 * Where install methods offered by the server itself are mounted, one slot per system.
 */
export function InstallFromServerSlot({ os, enrollment }: { os: OsKey; enrollment: HostEnrollmentView }) {
	return <WovenInstallFromServer os={os} serverUrl={enrollment.server_url} caSha256={enrollment.ca_sha256} />;
}

function ttlError(value: string): string | null {
	const minutes = Number(value);
	return Number.isInteger(minutes) && minutes >= 1 && minutes <= 1440 ? null : "Enter a whole number of minutes from 1 to 1440";
}

/** Creates an enrollment token and walks through installing Woven, then waits for the host to connect. */
export function AddHostDialog({ triggerLabel = "Add host", triggerVariant = "filled", onConnected }: AddHostDialogProps) {
	const [open, setOpen] = useState(false);
	const [label, setLabel] = useState("");
	const [ttl, setTtl] = useState(String(DEFAULT_TTL));
	const [pending, setPending] = useState(false);
	const [created, setCreated] = useState<Created | null>(null);
	const { toast } = useToast();

	const reset = (next: boolean) => {
		setOpen(next);
		if (!next) {
			// The token lives only in this component's state; closing drops it
			setCreated(null);
			setLabel("");
			setTtl(String(DEFAULT_TTL));
		}
	};

	const submit = async (event: FormEvent) => {
		event.preventDefault();
		if (ttlError(ttl)) {
			return;
		}
		setPending(true);
		try {
			const known = new Set((await hostsApi.all()).map((host) => host.id));
			const enrollment = await hostsApi.createEnrollment({ ...(label.trim() ? { label: label.trim() } : {}), ttl_minutes: Number(ttl) });
			setCreated({ enrollment, known });
		} catch (error) {
			const described = describeError(error);
			toast({
				title: "Could not create the token",
				description: described.message,
				tone: "error",
				...(described.requestId ? { copyText: described.requestId } : {}),
			});
		} finally {
			setPending(false);
		}
	};

	return (
		<Dialog
			open={open}
			onOpenChange={reset}
			trigger={
				<Button intent="primary" variant={triggerVariant} startIcon={<MdAdd aria-hidden="true" />}>
					{triggerLabel}
				</Button>
			}
			title="Add host"
			size="lg"
			description={
				created
					? "Run one command on the new host. The token works once and is shown only here."
					: "Create a one-time token that lets a new host enroll with this server."
			}
		>
			{created ? (
				<EnrollSteps created={created} onConnected={onConnected} />
			) : (
				<form onSubmit={(event) => void submit(event)} noValidate>
					<Stack>
						<TextField
							label="Name"
							hint="Optional. The host's own name is used when empty."
							maxLength={64}
							value={label}
							onChange={(event) => setLabel(event.target.value)}
						/>
						<TextField
							label="Token lifetime in minutes"
							type="number"
							inputMode="numeric"
							min={1}
							max={1440}
							value={ttl}
							error={ttlError(ttl)}
							onChange={(event) => setTtl(event.target.value)}
						/>
						<Stack direction="row" gap="sm">
							<Button type="submit" intent="primary" variant="filled" pending={pending} disabled={ttlError(ttl) !== null}>
								Create token
							</Button>
							<DialogClose asChild>
								<Button intent="neutral">Cancel</Button>
							</DialogClose>
						</Stack>
					</Stack>
				</form>
			)}
		</Dialog>
	);
}

function EnrollSteps({ created, onConnected }: { created: Created; onConnected: ((name: string) => void) | undefined }) {
	const { enrollment, known } = created;
	const client = useQueryClient();
	const [now, setNow] = useState(() => Date.now());
	useEffect(() => {
		const timer = window.setInterval(() => setNow(Date.now()), 1000);
		return () => window.clearInterval(timer);
	}, []);
	const remaining = formatCountdown(enrollment.expires_at, now);
	const expired = remaining === null;

	const watch = useQuery({
		queryKey: queryKeys.hosts.enrollWatch(),
		queryFn: () => hostsApi.all(),
		refetchInterval: WATCH_INTERVAL_MS,
		enabled: !expired,
	});
	const arrived = watch.data?.find((host) => !known.has(host.id));
	const connected = arrived?.status === "online" ? arrived : undefined;
	const connectedName = connected?.name;
	useEffect(() => {
		if (connectedName) {
			void client.invalidateQueries({ queryKey: queryKeys.hosts.all() });
			onConnected?.(connectedName);
		}
	}, [connectedName, client, onConnected]);

	const [os, setOs] = useState<OsKey>("linux");
	const [otherWays, setOtherWays] = useState(false);
	const [linuxInstall, setLinuxInstall] = useState<"tarball" | "package">("tarball");
	const enrollCommand =
		os === "windows" ? enrollment.commands.windows : linuxInstall === "package" ? enrollment.commands.linux_package : enrollment.commands.linux;

	return (
		<Stack>
			{expired ? (
				<Alert tone="warning" role="alert">
					This token has expired. Close the dialog and create a new one.
				</Alert>
			) : (
				<Text tone="muted">Token expires in {remaining}</Text>
			)}
			<InstallSources install={enrollment.install} os={os} onChange={setOs} />
			<Stack gap="sm">
				<Text tone="muted" size="sm">
					One-time token. The command does not contain it and asks for it at a hidden prompt.
				</Text>
				<CodeBlock code={enrollment.token} label="one-time token" />
			</Stack>
			<details onToggle={(event) => setOtherWays(event.currentTarget.open)}>
				<summary>Other ways to install</summary>
				{otherWays ? (
					<Stack>
						<OsChoice os={os} onChange={setOs} />
						<h3 className={classes.method}>From the release package</h3>
						<ol>
							<li>
								Download the Woven package for {os === "linux" ? "Linux" : "Windows"} from the{" "}
								<a href={RELEASES_URL} target="_blank" rel="noopener noreferrer">
									release page
								</a>{" "}
								and install it.
							</li>
							<li>
								{os === "linux"
									? "Run this as root on the host. Without sudo, leave the word sudo out of the commands here."
									: "Run this, and the commands below, in an elevated PowerShell on the host."}
							</li>
						</ol>
						{os === "linux" ? (
							<Select
								label="Installed from"
								showLabel
								value={linuxInstall}
								onValueChange={(value) => setLinuxInstall(value === "package" ? "package" : "tarball")}
								options={[
									{ value: "tarball", label: "Tarball or install script" },
									{ value: "package", label: "deb or rpm package" },
								]}
							/>
						) : null}
						<InstallCommand label="Enroll command" command={enrollCommand} />
						<InstallFromServerSlot key={os} os={os} enrollment={enrollment} />
					</Stack>
				) : null}
			</details>
			<div className={classes.waiting} role="status">
				{connected ? (
					<span>Connected: {connected.name}</span>
				) : arrived ? (
					<>
						<Spinner />
						<span>
							Enrolled as {arrived.name}. Waiting for it to connect...{" "}
							<Text as="span" tone="muted">
								It starts as a {arrived.visibility} host.{arrived.visibility === "public" ? ` ${PUBLIC_HOST_NOTE}` : ""}
							</Text>
						</span>
					</>
				) : expired ? (
					<span>Not connected</span>
				) : (
					<>
						<Spinner />
						<span>Waiting for Woven to connect...</span>
					</>
				)}
			</div>
			<Stack direction="row" gap="sm">
				<DialogClose asChild>
					<Button intent={connected ? "primary" : "neutral"} variant={connected ? "filled" : "outlined"}>
						{connected ? "Done" : "Close"}
					</Button>
				</DialogClose>
			</Stack>
		</Stack>
	);
}
