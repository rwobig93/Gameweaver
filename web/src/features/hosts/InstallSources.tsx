import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, SegmentedControl, Select, Tabs, Text } from "@/components/ui";
import type { components } from "@/lib/api/gen/schema";
import { InstallCommand } from "./InstallCommand";

type HostInstall = components["schemas"]["HostInstall"];
type OsCommands = components["schemas"]["OsCommands"];
type ReleaseHost = "github" | "gitlab";

/** The operating system of the new host. */
export type OsKey = "linux" | "windows";

const RELEASE_HOSTS: Record<ReleaseHost, string> = { github: "GitHub", gitlab: "GitLab" };
const OTHER_WAYS = "Use Other ways to install below.";
const VERIFYING = `This is temporary: close this dialog and create a new token in a minute, or use Other ways to install below with this token.`;

export interface OsChoiceProps {
	os: OsKey;
	onChange: (os: OsKey) => void;
}

/** Picks the operating system the commands are shown for. */
export function OsChoice({ os, onChange }: OsChoiceProps) {
	return (
		<Stack direction="row">
			<SegmentedControl
				label="Operating system"
				value={os}
				onChange={onChange}
				options={[
					{ value: "linux", label: "Linux" },
					{ value: "windows", label: "Windows" },
				]}
			/>
		</Stack>
	);
}

/** The one-line command for the chosen system and what it needs to run. */
function OneLine({ commands, os }: { commands: OsCommands; os: OsKey }) {
	return (
		<Stack gap="sm">
			<InstallCommand label="Install command" command={commands[os]} />
			<Text tone="muted" size="sm">
				{os === "linux"
					? "Run it on the new host as a user who can use sudo. On a system without sudo, run it as root and remove the word sudo."
					: "Run it on the new host in an elevated PowerShell (Run as administrator)."}
			</Text>
		</Stack>
	);
}

function FromServer({ install, os }: { install: HostInstall; os: OsKey }) {
	const { status, commands } = install.server;
	const otherWay = install.release.status === "ready" ? "Use the From GitHub or GitLab tab." : OTHER_WAYS;
	if (status === "verifying") {
		return <Alert role="note">This server is still verifying its Woven bundle after starting, so there is no command yet. {VERIFYING}</Alert>;
	}
	if (status !== "ready" || !commands) {
		return (
			<Alert tone="warning" role="note">
				No command from this server: it has no verified Woven bundle, or its address cannot be used in a command. {otherWay}
			</Alert>
		);
	}
	return (
		<Stack>
			<Text tone="muted">One command downloads Woven {install.version} from this server, installs it and configures it.</Text>
			<OneLine commands={commands} os={os} />
			{os === "windows" ? (
				<Alert role="note">Windows 10 and Server 2019 cannot use this command: their built-in curl has no TLS 1.3. {otherWay}</Alert>
			) : null}
		</Stack>
	);
}

function FromRelease({ install, os }: { install: HostInstall; os: OsKey }) {
	const { status, github, gitlab } = install.release;
	const [choice, setChoice] = useState<ReleaseHost>("github");
	const commands = { github, gitlab };
	const offered = (Object.keys(RELEASE_HOSTS) as ReleaseHost[]).filter((host) => commands[host]);
	const host = commands[choice] ? choice : offered[0];
	const selected = host ? commands[host] : null;
	if (status !== "ready" || !host || !selected) {
		const otherWay = install.server.status === "ready" ? "Use the From this server tab." : OTHER_WAYS;
		return install.server.status === "verifying" ? (
			<Alert role="note">This server is still verifying its Woven bundle, which the command checks the install script against. {VERIFYING}</Alert>
		) : (
			<Alert tone="warning" role="note">
				No command for a release: this server has no verified Woven bundle to check the install script against, is a development build, has no release
				address, or has an address that cannot be used in a command. {otherWay}
			</Alert>
		);
	}
	const missing = (Object.keys(RELEASE_HOSTS) as ReleaseHost[]).find((candidate) => !commands[candidate]);
	return (
		<Stack>
			<Text tone="muted">One command downloads Woven {install.version} from its public release, installs it and configures it.</Text>
			<Select
				label="Download from"
				showLabel
				hint={missing ? `${RELEASE_HOSTS[missing]} is not offered: this server has no ${RELEASE_HOSTS[missing]} address for its release.` : undefined}
				value={host}
				onValueChange={(value) => setChoice(value === "gitlab" ? "gitlab" : "github")}
				options={offered.map((value) => ({ value, label: RELEASE_HOSTS[value] }))}
			/>
			<OneLine commands={selected} os={os} />
		</Stack>
	);
}

export interface InstallSourcesProps extends OsChoiceProps {
	/** The commands the server built for this enrollment. */
	install: HostInstall;
}

/** The one-line install commands, one tab per place the new host downloads from. */
export function InstallSources({ install, os, onChange }: InstallSourcesProps) {
	return (
		<Tabs
			label="Download source"
			defaultValue={install.default_source}
			tabs={[
				{
					value: "server",
					label: "From this server",
					content: (
						<Stack>
							<OsChoice os={os} onChange={onChange} />
							<FromServer install={install} os={os} />
						</Stack>
					),
				},
				{
					value: "release",
					label: "From GitHub or GitLab",
					content: (
						<Stack>
							<OsChoice os={os} onChange={onChange} />
							<FromRelease install={install} os={os} />
						</Stack>
					),
				},
			]}
		/>
	);
}
