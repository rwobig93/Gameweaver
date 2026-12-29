import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, CodeBlock, Select, Skeleton, Text } from "@/components/ui";
import { formatBytes } from "@/features/metrics/format";
import { api, unwrap } from "@/lib/api/client";
import { describeError } from "@/lib/api/describeError";
import type { components } from "@/lib/api/gen/schema";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Hosts.module.css";
import { InstallCommand } from "./InstallCommand";

export type WovenInstallers = components["schemas"]["WovenInstallersView"];
export type WovenInstallerFile = components["schemas"]["WovenInstallerFile"];

type OsKey = "linux" | "windows";

const SCRIPT_KEY: Record<OsKey, string> = { linux: "install-sh", windows: "install-ps1" };
const KINDS: Record<OsKey, string[]> = { linux: ["tarball", "deb", "rpm"], windows: ["zip", "nsis"] };

/** Calls behind the server install methods. */
export class WovenInstallersApi {
	public async list(): Promise<WovenInstallers> {
		return unwrap(await api.GET("/api/v1/hosts/woven-installers"));
	}

	/** Download link of a bundle file; the session cookie authorizes it and no token is ever part of it. */
	public static href(name: string): string {
		return `/api/v1/hosts/woven-installers/${encodeURIComponent(name)}`;
	}
}

export const wovenInstallersApi = new WovenInstallersApi();

export interface WovenInstallFromServerProps {
	os: OsKey;
	/** Where Woven reaches this server, from the enrollment token. */
	serverUrl: string;
	/** Hex SHA-256 of the CA key the script pins before it sends the token. */
	caSha256: string;
}

//#region commands

function scriptCommand(os: OsKey, serverUrl: string, caSha256: string, kind: string): string {
	if (os === "linux") {
		return `sudo sh install.sh woven --server ${serverUrl} --ca-sha256 ${caSha256}${kind === "tarball" ? "" : ` --kind ${kind}`}`;
	}
	return `.\\install.ps1 -Component woven -Server ${serverUrl} -CaSha256 ${caSha256}${kind === "nsis" ? " -Kind nsis" : ""}`;
}

function offlineCommand(os: OsKey, serverUrl: string, caSha256: string, kind: string, fileName: string): string {
	if (os === "linux") {
		return `sudo sh install.sh woven --from-file ${fileName} --bundle-manifest woven-bundle.json --server ${serverUrl} --ca-sha256 ${caSha256}${kind === "tarball" ? "" : ` --kind ${kind}`}`;
	}
	return `.\\install.ps1 -Component woven -FromFile ${fileName} -BundleManifest woven-bundle.json -Server ${serverUrl} -CaSha256 ${caSha256}${kind === "nsis" ? " -Kind nsis" : ""}`;
}

//#endregion

/** Stands in for a command that would pass an IPv6 server address to install.sh, which refuses one. */
function NoScriptForIpv6() {
	return (
		<Alert role="note">
			The Linux install script does not accept an IPv6 server address. Set woven.public_host in the server configuration to a host name or IPv4 address,
			restart the server and create a new token. Or install the release package and enroll by hand: the enroll command above accepts an IPv6 address.
		</Alert>
	);
}

function DownloadLink({ name, label }: { name: string; label: string }) {
	return (
		<a href={WovenInstallersApi.href(name)} download>
			{label}
		</a>
	);
}

/** Install methods that use the Woven bundled with this server: the install script talking to the server, or an offline copy. */
export function WovenInstallFromServer({ os, serverUrl, caSha256 }: WovenInstallFromServerProps) {
	const query = useQuery({ queryKey: queryKeys.wovenBundle.installers(), queryFn: () => wovenInstallersApi.list(), retry: false });
	const [kind, setKind] = useState(KINDS[os][0] ?? "");
	const [method, setMethod] = useState<"script" | "offline">("script");

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		return (
			<Alert tone="warning" role="note">
				The installers bundled with this server could not be listed: {describeError(query.error).message}
			</Alert>
		);
	}
	const installers = query.data;
	const heading = <h3 className={classes.method}>Download from this server</h3>;
	if (installers.status !== "verified") {
		return (
			<Stack>
				{heading}
				<Text tone="muted">
					Not available: the Woven bundle of this server is {installers.status}
					{installers.reason ? ` (${installers.reason})` : ""}. Use the release package above.
				</Text>
			</Stack>
		);
	}
	const files = installers.files.filter((file) => file.os === os);
	const script = files.find((file) => file.key === SCRIPT_KEY[os]);
	const artifacts = files.filter((file) => file.role === "woven" && file.kind === kind);
	const kinds = KINDS[os].filter((candidate) => files.some((file) => file.role === "woven" && file.kind === candidate));
	const scriptName = script?.file_name ?? (os === "linux" ? "install.sh" : "install.ps1");
	// Brackets mark an IPv6 address; install.ps1 accepts one, install.sh does not
	const scriptRefusesAddress = os === "linux" && serverUrl.startsWith("https://[");

	return (
		<Stack>
			{heading}
			<Text tone="muted">Woven {installers.version}, the version bundled with this server and verified against its signed manifest.</Text>
			<Stack>
				<Select
					label="Method"
					showLabel
					value={method}
					onValueChange={(value) => setMethod(value === "offline" ? "offline" : "script")}
					options={[
						{ value: "script", label: "Install script (downloads from this server)" },
						{ value: "offline", label: "Offline copy" },
					]}
				/>
				<Select label="Install kind" showLabel value={kind} onValueChange={setKind} options={kinds.map((value) => ({ value, label: value }))} />
			</Stack>
			<p>
				Download: {script ? <DownloadLink name={script.key} label={scriptName} /> : null}
				{" - "}
				<DownloadLink name={installers.manifest_file} label={installers.manifest_file} />
				{" - "}
				<DownloadLink name={installers.signature_file} label={installers.signature_file} />
			</p>
			{method === "script" ? (
				scriptRefusesAddress ? (
					<NoScriptForIpv6 />
				) : (
					<>
						<InstallCommand label="Install command" command={scriptCommand(os, serverUrl, caSha256, kind)} />
						<Text tone="muted" size="sm">
							The script asks for the one-time token above (hidden prompt, or GW_ENROLL_TOKEN for unattended runs). Downloads do not use the token
							up; enrolling does. No minisign is needed: the script checks the signature with the checker bundled with this server. A script copy
							from another release needs internet access to fetch its own checker, or minisign 2.0 or newer.
						</Text>
					</>
				)
			) : (
				<>
					{artifacts.length === 0 ? <Text tone="muted">This bundle has no {kind} package.</Text> : null}
					<ul className={classes.links}>
						{artifacts.map((artifact) => {
							const checker = files.find((file) => file.role === "verifier" && file.target === artifact.target);
							return (
								<li key={artifact.key}>
									<DownloadLink name={artifact.key} label={artifact.file_name} /> ({formatBytes(artifact.size)}, {artifact.target})
									{checker ? (
										<>
											{" - checker "}
											<DownloadLink name={checker.key} label={checker.file_name} />
										</>
									) : null}
									<CodeBlock code={`SHA-256 ${artifact.sha256}`} label={`checksum of ${artifact.file_name}`} copyable={false} />
									{scriptRefusesAddress ? null : (
										<InstallCommand label="Install command" command={offlineCommand(os, serverUrl, caSha256, kind, artifact.file_name)} />
									)}
								</li>
							);
						})}
					</ul>
					{scriptRefusesAddress ? (
						<NoScriptForIpv6 />
					) : (
						<Text tone="muted" size="sm">
							Copy the package, {scriptName}, the checker and both manifest files into one folder on the host, then run the command there.
						</Text>
					)}
				</>
			)}
		</Stack>
	);
}
