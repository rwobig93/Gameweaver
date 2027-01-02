import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { CollapsibleSection } from "@/components/filter";
import { Alert, Badge, type BadgeTone, ErrorState, Skeleton, Text } from "@/components/ui";
import { formatBytes } from "@/features/metrics/format";
import { api, unwrap } from "@/lib/api/client";
import { describeError } from "@/lib/api/describeError";
import type { components } from "@/lib/api/gen/schema";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";

export type WovenBundle = components["schemas"]["WovenBundleView"];

const STATUS_TONE: Record<string, BadgeTone> = { verified: "success", verifying: "info", missing: "warning", invalid: "error" };

/** Calls behind the Woven bundle section. */
export class WovenBundleApi {
	public async status(): Promise<WovenBundle> {
		return unwrap(await api.GET("/api/v1/updates/woven-bundle"));
	}
}

export const wovenBundleApi = new WovenBundleApi();

/** Admin > Updates section: the Woven bundled with this server, the Woven update source and the release fallback. */
export function WovenBundleStatus() {
	const query = useQuery({ queryKey: queryKeys.wovenBundle.status(), queryFn: () => wovenBundleApi.status(), retry: false });
	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const bundle = query.data;
	return (
		<CollapsibleSection
			id="updates-woven"
			title="Woven for hosts"
			searchContent
			pinned={bundle.fallback_hosts > 0}
			actions={<Badge tone={STATUS_TONE[bundle.status] ?? "neutral"}>bundle {bundle.status}</Badge>}
		>
			{bundle.fallback_hosts > 0 ? (
				<Alert tone="warning">
					Release fallback in use for {bundle.fallback_hosts} {bundle.fallback_hosts === 1 ? "host" : "hosts"}:{" "}
					{bundle.fallback_reason ?? "the bundle cannot be used"}
				</Alert>
			) : null}
			<Text>
				Hosts update to{" "}
				{bundle.source === "release" ? (
					<strong>the latest Woven release from the update manifest</strong>
				) : (
					<strong>the Woven bundled with this server ({bundle.expected_version})</strong>
				)}
				. Change the Woven source (<code>updates.woven_source</code>) in{" "}
				<Link to="/admin/settings" hash="settings-updates">
					settings
				</Link>
				.
			</Text>
			<Text tone="muted" size="sm">
				Release fallback (<code>updates.woven_release_fallback</code>) is {bundle.release_fallback ? "on" : "off"}.{" "}
				{bundle.source === "release"
					? "It has no effect while hosts follow the latest release."
					: "When on, hosts the bundle cannot serve are offered the latest release, which can be newer than this server."}
			</Text>
			{bundle.reason ? (
				<Alert tone={bundle.status === "invalid" ? "error" : "warning"} role="note">
					{bundle.reason}
				</Alert>
			) : null}
			{bundle.warnings.map((warning) => (
				<Alert key={warning} tone="warning" role="note">
					{warning}
				</Alert>
			))}
			<Text tone="muted" size="sm">
				{bundle.location?.path ? (
					<>
						Location: <code>{bundle.location.path}</code> (
						{bundle.location.source === "boot_config" ? "updates.woven_bundle_dir" : `${bundle.location.install_kind} install`})
					</>
				) : (
					"This install has no bundle location."
				)}
				{bundle.verified_at ? ` - verified ${formatDateTime(bundle.verified_at)}` : null}
			</Text>
			{bundle.artifacts.length > 0 ? (
				<details>
					<summary>
						{bundle.artifacts.length} files in Woven {bundle.version}
					</summary>
					<ul>
						{bundle.artifacts.map((artifact) => (
							<li key={artifact.key}>
								<code>{artifact.key}</code>{" "}
								<Text as="span" tone="muted">
									{formatBytes(artifact.size)}
								</Text>
							</li>
						))}
					</ul>
				</details>
			) : null}
		</CollapsibleSection>
	);
}
