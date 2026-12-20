import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Badge, type BadgeTone, ErrorState, Skeleton } from "@/components/ui";
import classes from "@/features/admin/Admin.module.css";
import { formatBytes } from "@/features/metrics/format";
import { api, unwrap } from "@/lib/api/client";
import { describeError } from "@/lib/api/describeError";
import type { components } from "@/lib/api/gen/schema";
import { queryKeys } from "@/lib/api/keys";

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
		<section className={classes.section} aria-label="Woven for hosts">
			<div className={classes.row}>
				<strong>Woven for hosts</strong>
				<Badge tone={STATUS_TONE[bundle.status] ?? "neutral"}>bundle {bundle.status}</Badge>
			</div>
			{bundle.fallback_hosts > 0 ? (
				<p className={classes.warning} role="status">
					Release fallback in use for {bundle.fallback_hosts} {bundle.fallback_hosts === 1 ? "host" : "hosts"}:{" "}
					{bundle.fallback_reason ?? "the bundle cannot be used"}
				</p>
			) : null}
			<p>
				Hosts update to{" "}
				{bundle.source === "release" ? (
					<strong>the latest Woven release from the update manifest</strong>
				) : (
					<strong>the Woven bundled with this server ({bundle.expected_version})</strong>
				)}
				. Change it with <code>updates.woven_source</code> in{" "}
				<Link to="/admin/settings" hash="settings-updates">
					settings
				</Link>
				.
			</p>
			<p className={classes.hint}>
				Release fallback (<code>updates.woven_release_fallback</code>) is {bundle.release_fallback ? "on" : "off"}.{" "}
				{bundle.source === "release"
					? "It has no effect while hosts follow the latest release."
					: "When on, hosts the bundle cannot serve are offered the latest release, which can be newer than this server."}
			</p>
			{bundle.reason ? <p className={bundle.status === "invalid" ? classes.alert : classes.warning}>{bundle.reason}</p> : null}
			{bundle.warnings.map((warning) => (
				<p key={warning} className={classes.warning}>
					{warning}
				</p>
			))}
			<p className={classes.hint}>
				{bundle.location?.path ? (
					<>
						Location: <code>{bundle.location.path}</code> (
						{bundle.location.source === "boot_config" ? "updates.woven_bundle_dir" : `${bundle.location.install_kind} install`})
					</>
				) : (
					"This install has no bundle location."
				)}
				{bundle.verified_at ? ` - verified ${new Date(bundle.verified_at).toLocaleString()}` : null}
			</p>
			{bundle.artifacts.length > 0 ? (
				<details>
					<summary>
						{bundle.artifacts.length} files in Woven {bundle.version}
					</summary>
					<ul className={classes.stack}>
						{bundle.artifacts.map((artifact) => (
							<li key={artifact.key}>
								<code>{artifact.key}</code> <span className={classes.muted}>{formatBytes(artifact.size)}</span>
							</li>
						))}
					</ul>
				</details>
			) : null}
		</section>
	);
}
