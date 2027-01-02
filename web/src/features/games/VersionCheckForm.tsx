import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, Button, ErrorState, FormRow, Select, Skeleton, Switch, TextArea, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { gamesApi, type VersionCheck, type VersionCheckSetup } from "./api";
import { VersionCheckTester } from "./VersionCheckTester";

interface FormValues {
	enabled: boolean;
	autoFetch: boolean;
	url: string;
	versionSelector: string;
	versionPattern: string;
	windowsName: string;
	linuxName: string;
	downloadSelector: string;
	hashSelector: string;
	hashAlgo: "sha1" | "sha256";
	followSelector: string;
	followTemplate: string;
	values: string;
	versionTemplate: string;
	downloadTemplate: string;
	fileNameTemplate: string;
	hashFile: string;
	hosts: string;
}

const BLANK: FormValues = {
	enabled: false,
	autoFetch: false,
	url: "",
	versionSelector: ".",
	versionPattern: "",
	windowsName: "",
	linuxName: "",
	downloadSelector: "",
	hashSelector: "",
	hashAlgo: "sha256",
	followSelector: "",
	followTemplate: "",
	values: "",
	versionTemplate: "",
	downloadTemplate: "",
	fileNameTemplate: "",
	hashFile: "",
	hosts: "",
};

/** The fields that stand under "Advanced". */
const ADVANCED = [
	"versionPattern",
	"followSelector",
	"followTemplate",
	"downloadSelector",
	"downloadTemplate",
	"hashSelector",
	"hashFile",
	"hashAlgo",
	"fileNameTemplate",
	"versionTemplate",
	"windowsName",
	"linuxName",
	"values",
] as const satisfies readonly (keyof FormValues)[];

/** The field each location of a refused setup points at; longer locations come before their prefixes. */
const LOCATIONS: [string, keyof FormValues][] = [
	["config.url", "url"],
	["config.version_selector", "versionSelector"],
	["config.version_pattern", "versionPattern"],
	["config.follow.url_template", "followTemplate"],
	["config.follow", "followSelector"],
	["config.download_url_selector", "downloadSelector"],
	["config.download_url_template", "downloadTemplate"],
	["config.hash_selector", "hashSelector"],
	["config.hash_file", "hashFile"],
	["config.file_name_template", "fileNameTemplate"],
	["config.version_template", "versionTemplate"],
	["config.os_names", "windowsName"],
	["config.values", "values"],
	["allowed_download_hosts", "hosts"],
	["auto_fetch", "autoFetch"],
];

/** The field and text of a server message such as `config.url: not a valid URL`. */
function fieldError(message: string | null): { field: keyof FormValues; text: string } | null {
	const match = /^([a-z_]+(?:\.\w+)*): (.+)$/s.exec(message ?? "");
	const found = LOCATIONS.find(([location]) => match?.[1] === location || match?.[1]?.startsWith(`${location}.`));
	return match?.[2] && found ? { field: found[1], text: match[2] } : null;
}

const optional = (text: string) => text.trim() || null;

/** The `name = selector` lines as an object. A line without `=` becomes a name the server refuses, so it is not lost silently. */
function namedValues(text: string): Record<string, string> {
	return Object.fromEntries(
		text
			.split("\n")
			.map((line) => line.trim())
			.filter(Boolean)
			.map((line) => {
				const at = line.indexOf("=");
				return at < 0 ? [line, ""] : [line.slice(0, at).trim(), line.slice(at + 1).trim()];
			}),
	);
}

function valuesOf(check: VersionCheck | null): FormValues {
	if (!check) {
		return BLANK;
	}
	const config = check.config;
	return {
		enabled: check.enabled,
		autoFetch: check.auto_fetch,
		url: config.url,
		versionSelector: config.version_selector,
		versionPattern: config.version_pattern ?? "",
		windowsName: config.os_names?.windows ?? "",
		linuxName: config.os_names?.linux ?? "",
		downloadSelector: config.download_url_selector ?? "",
		hashSelector: config.hash_selector ?? "",
		hashAlgo: config.hash_algo ?? "sha256",
		followSelector: config.follow?.url_selector ?? "",
		followTemplate: config.follow?.url_template ?? "",
		values: Object.entries(config.values ?? {})
			.map(([name, selector]) => `${name} = ${selector}`)
			.join("\n"),
		versionTemplate: config.version_template ?? "",
		downloadTemplate: config.download_url_template ?? "",
		fileNameTemplate: config.file_name_template ?? "",
		hashFile: config.hash_file?.url_template ?? "",
		hosts: check.allowed_download_hosts.join("\n"),
	};
}

/** The request body for a form state, or null while the URL or version selector is missing. */
export function setupOf(values: FormValues): VersionCheckSetup | null {
	if (values.url.trim() === "" || values.versionSelector.trim() === "") {
		return null;
	}
	const follow = { url_selector: optional(values.followSelector), url_template: optional(values.followTemplate) };
	const hashFile = optional(values.hashFile);
	const osNames = { windows: optional(values.windowsName), linux: optional(values.linuxName) };
	return {
		enabled: values.enabled,
		auto_fetch: values.autoFetch,
		allowed_download_hosts: values.hosts
			.split(/[\s,]+/)
			.map((host) => host.trim())
			.filter(Boolean),
		config: {
			url: values.url.trim(),
			version_selector: values.versionSelector.trim(),
			version_pattern: optional(values.versionPattern),
			os_names: osNames.windows || osNames.linux ? osNames : null,
			download_url_selector: optional(values.downloadSelector),
			hash_selector: optional(values.hashSelector),
			hash_algo: values.hashAlgo,
			follow: follow.url_selector || follow.url_template ? follow : null,
			values: namedValues(values.values),
			version_template: optional(values.versionTemplate),
			download_url_template: optional(values.downloadTemplate),
			file_name_template: optional(values.fileNameTemplate),
			hash_file: hashFile ? { url_template: hashFile } : null,
		},
	};
}

function Form({ gameId, initial }: { gameId: string; initial: VersionCheck | null }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [values, setValues] = useState(valuesOf(initial));
	const [serverError, setServerError] = useState<string | null>(null);
	const [advanced, setAdvanced] = useState(() => ADVANCED.some((field) => valuesOf(initial)[field] !== BLANK[field]));
	const refused = fieldError(serverError);
	const errorOf = (field: keyof FormValues) => (refused?.field === field ? refused.text : undefined);
	const set = (patch: Partial<FormValues>) => setValues((previous) => ({ ...previous, ...patch }));
	const setup = setupOf(values);

	const save = useMutation({
		mutationFn: (body: VersionCheckSetup) => gamesApi.saveVersionCheck(gameId, body),
		onSuccess: (saved) => {
			setServerError(null);
			client.setQueryData(queryKeys.catalog.versionCheck(gameId), saved);
			toast({ title: "Version check saved", tone: "success" });
		},
		onError: (error) => {
			const { message } = describeError(error);
			setServerError(message);
			const field = fieldError(message)?.field;
			// What makes automatic downloads possible stands under Advanced too
			if (field && (field === "autoFetch" || (ADVANCED as readonly string[]).includes(field))) {
				setAdvanced(true);
			}
		},
	});

	return (
		<form
			onSubmit={(event) => {
				event.preventDefault();
				if (setup) {
					save.mutate(setup);
				}
			}}
		>
			<Stack>
				<Switch label="Check hourly" checked={values.enabled} onCheckedChange={(enabled) => set({ enabled })} />
				<TextField
					label="URL to fetch"
					error={errorOf("url")}
					type="url"
					value={values.url}
					onChange={(e) => set({ url: e.target.value })}
					hint="https, unless the host is on the server's private host allowlist"
				/>
				<TextField
					label="Version selector"
					error={errorOf("versionSelector")}
					value={values.versionSelector}
					onChange={(e) => set({ versionSelector: e.target.value })}
					hint="A dot for the whole response, or a JSONPath such as $.latest.release"
				/>
				<TextArea
					label="Allowed download hosts"
					error={errorOf("hosts")}
					hint="One host per line; *.example.org allows subdomains. Every request and redirect must stay within these hosts."
					rows={3}
					value={values.hosts}
					spellCheck={false}
					onChange={(e) => set({ hosts: e.target.value })}
				/>
				<Switch label="Download new versions automatically" checked={values.autoFetch} onCheckedChange={(autoFetch) => set({ autoFetch })} />
				<Section title="Advanced" level={3} collapse={{ open: advanced, onToggle: () => setAdvanced(!advanced) }}>
					<Stack>
						<FormRow>
							<TextField
								label="Version inside a file name"
								error={errorOf("versionPattern")}
								value={values.versionPattern}
								onChange={(e) => set({ versionPattern: e.target.value })}
								hint="Optional, when the selector gives a file name or URL, such as game-{version}.zip"
							/>
							<TextField
								label="Second request selector"
								error={errorOf("followSelector")}
								value={values.followSelector}
								onChange={(e) => set({ followSelector: e.target.value })}
								hint="Optional JSONPath giving the URL of a second response; {version} stands for the selected version"
							/>
						</FormRow>
						<FormRow>
							<TextField
								label="Download URL selector"
								error={errorOf("downloadSelector")}
								value={values.downloadSelector}
								onChange={(e) => set({ downloadSelector: e.target.value })}
								hint="Optional"
							/>
							<TextField
								label="Hash selector"
								error={errorOf("hashSelector")}
								value={values.hashSelector}
								onChange={(e) => set({ hashSelector: e.target.value })}
								hint="Optional, read from the same response as the download URL"
							/>
							<Select
								label="Hash algorithm"
								error={errorOf("hashAlgo")}
								showLabel
								value={values.hashAlgo}
								options={[
									{ value: "sha256", label: "SHA-256" },
									{ value: "sha1", label: "SHA-1" },
								]}
								onValueChange={(hashAlgo) => set({ hashAlgo: hashAlgo === "sha1" ? "sha1" : "sha256" })}
							/>
						</FormRow>
						<FormRow>
							<TextField
								label="Download URL"
								error={errorOf("downloadTemplate")}
								value={values.downloadTemplate}
								onChange={(e) => set({ downloadTemplate: e.target.value })}
								hint="Optional, instead of the selector: an https URL with {version} in it"
							/>
							<TextField
								label="Hash file URL"
								error={errorOf("hashFile")}
								value={values.hashFile}
								onChange={(e) => set({ hashFile: e.target.value })}
								hint="Optional, instead of the hash selector: an https URL of a file that holds the hash, or a list of hashes and file names"
							/>
						</FormRow>
						<FormRow>
							<TextField
								label="Second request URL"
								error={errorOf("followTemplate")}
								value={values.followTemplate}
								onChange={(e) => set({ followTemplate: e.target.value })}
								hint="Optional, instead of its selector: an https URL with {version} in it"
							/>
							<TextField
								label="File name"
								error={errorOf("fileNameTemplate")}
								value={values.fileNameTemplate}
								onChange={(e) => set({ fileNameTemplate: e.target.value })}
								hint="Optional, when the download URL does not end with it, such as game-{version}.zip"
							/>
							<TextField
								label="Version to record"
								error={errorOf("versionTemplate")}
								value={values.versionTemplate}
								onChange={(e) => set({ versionTemplate: e.target.value })}
								hint="Optional, such as {version}-{build}"
							/>
						</FormRow>
						<FormRow>
							<TextField
								label="Name for Windows"
								error={errorOf("windowsName")}
								value={values.windowsName}
								onChange={(e) => set({ windowsName: e.target.value })}
								hint="Optional, for one file per system: what {os} stands for in the download URL, file name and hash"
							/>
							<TextField
								label="Name for Linux"
								error={errorOf("linuxName")}
								value={values.linuxName}
								onChange={(e) => set({ linuxName: e.target.value })}
								hint="Optional, such as linux-x64"
							/>
						</FormRow>
						<TextArea
							label="More values"
							error={errorOf("values")}
							hint="One per line as name = selector, read from the same response as the download URL. The URLs, the file name and the version can use them like {version}."
							rows={2}
							value={values.values}
							spellCheck={false}
							onChange={(e) => set({ values: e.target.value })}
						/>
					</Stack>
				</Section>
				{initial?.enabled && !initial.has_server ? (
					<Alert tone="info" role="note">
						Checked once the game has a server
					</Alert>
				) : null}
				{initial?.last_error ? (
					<Alert tone="warning" role="note">
						Last check failed: {initial.last_error}
					</Alert>
				) : null}
				{serverError ? <Alert tone="error">{serverError}</Alert> : null}
				<Stack direction="row" gap="sm">
					<Button type="submit" pending={save.isPending} disabled={!setup}>
						Save version check
					</Button>
				</Stack>
				<VersionCheckTester gameId={gameId} setup={setup} />
			</Stack>
		</form>
	);
}

/** Loads the version check of a manual game and shows its form with the tester. */
export function VersionCheckForm({ gameId }: { gameId: string }) {
	const check = useQuery({ queryKey: queryKeys.catalog.versionCheck(gameId), queryFn: () => gamesApi.versionCheck(gameId) });
	if (check.isPending) {
		return (
			<div role="status" aria-label="Loading version check">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (check.isError) {
		const described = describeError(check.error);
		return (
			<ErrorState message={described.message} {...(described.requestId ? { requestId: described.requestId } : {})} onRetry={() => void check.refetch()} />
		);
	}
	return <Form gameId={gameId} initial={check.data} />;
}
