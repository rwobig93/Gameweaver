import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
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
	downloadSelector: string;
	hashSelector: string;
	hashAlgo: "sha1" | "sha256";
	followSelector: string;
	hosts: string;
}

const BLANK: FormValues = {
	enabled: false,
	autoFetch: false,
	url: "",
	versionSelector: ".",
	downloadSelector: "",
	hashSelector: "",
	hashAlgo: "sha256",
	followSelector: "",
	hosts: "",
};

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
		downloadSelector: config.download_url_selector ?? "",
		hashSelector: config.hash_selector ?? "",
		hashAlgo: config.hash_algo ?? "sha256",
		followSelector: config.follow?.url_selector ?? "",
		hosts: check.allowed_download_hosts.join("\n"),
	};
}

/** The request body for a form state, or null while the URL or version selector is missing. */
export function setupOf(values: FormValues): VersionCheckSetup | null {
	if (values.url.trim() === "" || values.versionSelector.trim() === "") {
		return null;
	}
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
			download_url_selector: values.downloadSelector.trim() || null,
			hash_selector: values.hashSelector.trim() || null,
			hash_algo: values.hashAlgo,
			follow: values.followSelector.trim() ? { url_selector: values.followSelector.trim() } : null,
		},
	};
}

function Form({ gameId, initial }: { gameId: string; initial: VersionCheck | null }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [values, setValues] = useState(valuesOf(initial));
	const [serverError, setServerError] = useState<string | null>(null);
	const set = (patch: Partial<FormValues>) => setValues((previous) => ({ ...previous, ...patch }));
	const setup = setupOf(values);

	const save = useMutation({
		mutationFn: (body: VersionCheckSetup) => gamesApi.saveVersionCheck(gameId, body),
		onSuccess: (saved) => {
			setServerError(null);
			client.setQueryData(queryKeys.catalogue.versionCheck(gameId), saved);
			toast({ title: "Version check saved", tone: "success" });
		},
		onError: (error) => setServerError(describeError(error).message),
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
					type="url"
					value={values.url}
					onChange={(e) => set({ url: e.target.value })}
					hint="https, unless the host is on the server's private host allowlist"
				/>
				<FormRow>
					<TextField
						label="Version selector"
						value={values.versionSelector}
						onChange={(e) => set({ versionSelector: e.target.value })}
						hint="A dot for the whole response, or a JSONPath such as $.latest.release"
					/>
					<TextField
						label="Second request selector"
						value={values.followSelector}
						onChange={(e) => set({ followSelector: e.target.value })}
						hint="Optional JSONPath giving the URL of a second response; {version} stands for the selected version"
					/>
				</FormRow>
				<FormRow>
					<TextField
						label="Download URL selector"
						value={values.downloadSelector}
						onChange={(e) => set({ downloadSelector: e.target.value })}
						hint="Optional"
					/>
					<TextField
						label="Hash selector"
						value={values.hashSelector}
						onChange={(e) => set({ hashSelector: e.target.value })}
						hint="Optional, read from the same response as the download URL"
					/>
					<Select
						label="Hash algorithm"
						showLabel
						value={values.hashAlgo}
						options={[
							{ value: "sha256", label: "SHA-256" },
							{ value: "sha1", label: "SHA-1" },
						]}
						onValueChange={(hashAlgo) => set({ hashAlgo: hashAlgo === "sha1" ? "sha1" : "sha256" })}
					/>
				</FormRow>
				<TextArea
					label="Allowed download hosts"
					hint="One host per line; *.example.org allows subdomains. Every request and redirect must stay within these hosts."
					rows={3}
					value={values.hosts}
					spellCheck={false}
					onChange={(e) => set({ hosts: e.target.value })}
				/>
				<Switch label="Download new versions automatically" checked={values.autoFetch} onCheckedChange={(autoFetch) => set({ autoFetch })} />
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
	const check = useQuery({ queryKey: queryKeys.catalogue.versionCheck(gameId), queryFn: () => gamesApi.versionCheck(gameId) });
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
