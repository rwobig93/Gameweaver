/** Words of keys that are not written as ordinary words. */
const WORDS: Readonly<Record<string, string>> = {
	api: "API",
	id: "ID",
	ip: "IP",
	mfa: "MFA",
	smtp: "SMTP",
	sso: "SSO",
	steam: "Steam",
	stepup: "step-up",
	url: "URL",
	woven: "Woven",
};

/** Setting groups whose name the section heading or the rest of the key already says. */
const IMPLIED_GROUPS: readonly string[] = ["auth", "catalogue", "files", "jobs", "net", "security", "ui", "updates"];

/** Names for the settings whose key does not read as one. */
const SETTING_NAMES: ReadonlyMap<string, string> = new Map([
	["auth.registration_enabled", "Allow self-registration"],
	["auth.sso_only", "Sign in with a provider only"],
	["auth.stepup.hosts", "Ask for a code: hosts"],
	["auth.stepup.secrets", "Ask for a code: stored secrets"],
	["auth.stepup.tokens", "Ask for a code: API tokens"],
	["auth.stepup.updates", "Ask for a code: updates"],
	["auth.stepup.users_roles", "Ask for a code: accounts and roles"],
	["catalogue.max_import_bytes", "Largest catalogue import (bytes)"],
	["catalogue.public_export", "Public catalogue export"],
	["catalogue.upstream_minisign_pubkey", "Upstream catalogue public key"],
	["catalogue.upstream_url", "Upstream catalogue URL"],
	["commands.retention_days", "Finished activity history (days)"],
	["currency.charge_own_hosts", "Charge on own hosts"],
	["currency.transfer_moves_cost", "Move the cost on ownership transfer"],
	["files.max_upload_bytes", "Largest upload (bytes)"],
	["hosts.default_visibility", "Default host visibility"],
	["metrics.host_retention_days", "Host metric history (days)"],
	["metrics.server_retention_days", "Game server metric history (days)"],
	["ports.reachability_probe", "Port reachability probe"],
	["profiles.auto_cleanup", "Delete unused shared profiles"],
	["profiles.max_file_bytes", "Largest profile file (bytes)"],
	["security.autoblock.block_secs", "First block length (seconds)"],
	["security.autoblock.enabled", "Automatic blocking"],
	["security.autoblock.max_block_secs", "Longest block (seconds)"],
	["security.autoblock.threshold", "Failures before a block"],
	["security.autoblock.window_secs", "Failure counting window (seconds)"],
	["security.ip_rules.enabled", "Apply IP rules"],
	["smtp.ca_certificate", "SMTP relay CA certificate"],
	["smtp.max_per_minute", "Emails per minute"],
	["smtp.timeout_secs", "SMTP timeout (seconds)"],
	["smtp.tls_mode", "SMTP encryption"],
	["smtp.trust_all_certificates", "Trust all SMTP certificates"],
	["steam.excluded_name_patterns", "Excluded name patterns"],
	["steam.server_name_patterns", "Dedicated server name patterns"],
	["steam.sync_enabled", "Daily Steam sync"],
	["steam.web_api_key", "Steam Web API key"],
	["ui.banner_bottom", "Bottom banner"],
	["ui.banner_top", "Top banner"],
	["updates.auto_install", "Install updates automatically"],
	["updates.check_enabled", "Check for updates"],
	["updates.health_timeout_secs", "Update health timeout (seconds)"],
	["updates.keep_snapshots", "Update snapshots to keep"],
	["updates.manifest_url", "Release manifest URL"],
	["updates.woven_auto_update", "Update Woven automatically"],
	["updates.woven_release_fallback", "Fall back to the latest Woven release"],
	["updates.woven_source", "Woven update source"],
	["users.avatar_max_bytes", "Largest avatar (bytes)"],
]);

/** Names for the background jobs whose job name does not read as one. */
const JOB_NAMES: ReadonlyMap<string, string> = new Map([
	["audit.retention", "Audit event cleanup"],
	["backups.schedule", "Scheduled backups"],
	["catalogue.upstream", "Upstream catalogue import"],
	["commands.lease_expiry", "Requeue expired commands"],
	["commands.retention", "Finished activity cleanup"],
	["email.retention", "Email cleanup"],
	["hosts.enroll_tokens_cleanup", "Expired enrollment token cleanup"],
	["hosts.metrics_retention", "Host metric history cleanup"],
	["jobs.prune", "Job history cleanup"],
	["manual.version_check", "Manual game version check"],
	["mods.update_check", "Mod update check"],
	["notifications.retention", "Notification cleanup"],
	["profiles.cleanup", "Unused shared profile cleanup"],
	["server_schedules.dispatch", "Scheduled server tasks"],
	["servers.metrics_retention", "Game server metric history cleanup"],
	["sessions.cleanup", "Session and token cleanup"],
	["updates.check", "Check for Gameweaver releases"],
	["updates.woven_auto_rollout", "Automatic Woven updates"],
]);

function sentence(parts: readonly string[]): string {
	const text = parts
		.join("_")
		.split("_")
		.map((word) => WORDS[word] ?? word)
		.join(" ");
	return text.charAt(0).toUpperCase() + text.slice(1);
}

/** A readable name for a setting key; the key itself is shown beside it. */
export function settingName(key: string): string {
	const named = SETTING_NAMES.get(key);
	if (named) {
		return named;
	}
	const parts = key.split(".");
	return sentence(parts.length > 1 && IMPLIED_GROUPS.includes(parts[0] ?? "") ? parts.slice(1) : parts);
}

/** A readable name for a background job; the job name itself is shown beside it. */
export function jobName(name: string): string {
	return JOB_NAMES.get(name) ?? sentence(name.split("."));
}
