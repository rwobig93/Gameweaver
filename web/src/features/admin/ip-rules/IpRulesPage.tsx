import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { type DataColumn, DataTable, KeyValueList, ListToolbar } from "@/components/data";
import { Section } from "@/components/layout";
import { Alert, Badge, EmptyState, ErrorState, Select, Skeleton, Text } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "../Admin.module.css";
import { AdminPage } from "../AdminPage";
import { AddRuleDialog } from "./AddRuleDialog";
import { type IpRuleView, ipRulesApi } from "./api";
import { RemoveRuleButton } from "./RemoveRuleButton";
import {
	type ActionFilter,
	activeAutoBlocks,
	expiryText,
	filterRules,
	isFiltered,
	NO_FILTERS,
	type RuleFilters,
	type SourceFilter,
	type StatusFilter,
} from "./rules";

const ACTION_FILTERS = [
	{ value: "all", label: "Any action" },
	{ value: "allow", label: "Allow" },
	{ value: "deny", label: "Deny" },
];
const SOURCE_FILTERS = [
	{ value: "all", label: "Any source" },
	{ value: "manual", label: "Manual" },
	{ value: "auto", label: "Automatic" },
];
const STATUS_FILTERS = [
	{ value: "all", label: "Any status" },
	{ value: "active", label: "Active" },
	{ value: "expired", label: "Expired" },
];

function columns(onChanged: () => void): DataColumn<IpRuleView>[] {
	return [
		{ id: "cidr", header: "Address or range", primary: true, cell: (rule) => <code>{rule.cidr}</code> },
		{
			id: "action",
			header: "Action",
			cell: (rule) => <Badge tone={rule.action === "allow" ? "success" : "error"}>{rule.action === "allow" ? "Allow" : "Deny"}</Badge>,
		},
		{ id: "source", header: "Source", cell: (rule) => (rule.source === "auto" ? "Automatic" : (rule.created_by_name ?? "Manual")) },
		{ id: "reason", header: "Reason", cell: (rule) => rule.reason },
		{ id: "expires", header: "Expires", cell: expiryText },
		{ id: "hits", header: "Hits", align: "end", cell: (rule) => rule.hits.toLocaleString() },
		{ id: "remove", header: "Actions", cell: (rule) => <RemoveRuleButton rule={rule} onRemoved={onChanged} /> },
	];
}

/** IP allow and deny rules: the caller's own address, the rules with filters and the automatic blocks. */
export function IpRulesPage() {
	const queryClient = useQueryClient();
	const [filters, setFilters] = useState<RuleFilters>(NO_FILTERS);
	const query = useQuery({ queryKey: queryKeys.admin.ipRules(), queryFn: () => ipRulesApi.list(), retry: false, staleTime: 0 });
	const refresh = () => void queryClient.invalidateQueries({ queryKey: queryKeys.admin.ipRules() });

	if (query.isPending || query.isError) {
		const error = query.isError ? describeError(query.error) : null;
		return (
			<AdminPage title="IP rules">
				{error ? (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
				) : (
					<Skeleton shape="block" />
				)}
			</AdminPage>
		);
	}
	const listing = query.data;
	const blocks = activeAutoBlocks(listing.rules);

	return (
		<AdminPage title="IP rules" actions={<AddRuleDialog listing={listing} onSaved={refresh} />}>
			<Section title="Your address">
				<KeyValueList
					items={[
						{
							label: "Address",
							value: (
								<>
									<code>{listing.your_ip}</code> {listing.your_ip_local ? <Badge tone="info">Local, never blocked</Badge> : null}{" "}
									{listing.allowlist_mode ? <Badge tone="warning">Allowlist mode</Badge> : null}
								</>
							),
						},
					]}
				/>
				{listing.enabled ? null : (
					<Alert tone="error">
						IP rules are turned off by <code>security.ip_rules.enabled</code>; no rule applies.
					</Alert>
				)}
				{listing.local_bypassed_last_hour > 0 && listing.rules.length > 0 ? (
					<Alert tone="error">
						{listing.local_bypassed_last_hour} {listing.local_bypassed_last_hour === 1 ? "request" : "requests"} from this host bypassed the rules
						in the last hour. If a reverse proxy runs on this host, it must send <code>X-Forwarded-For</code> and be listed in{" "}
						<code>http.trusted_proxies</code>; otherwise every visitor looks local and no rule applies to them.
					</Alert>
				) : null}
				<Text tone="muted" size="sm">
					Deny rules always win. Once any allow rule exists, only addresses with an allow rule get in. Clients on the server host itself are never
					blocked. Behind a reverse proxy, list the proxy in <code>http.trusted_proxies</code> so the real client address is used.
				</Text>
			</Section>

			<Section title="Rules" flush>
				<ListToolbar
					searchLabel="Search rules"
					text={filters.text}
					onTextChange={(text) => setFilters({ ...filters, text })}
					activeChildren={[filters.action, filters.source, filters.status].filter((value) => value !== "all").length}
				>
					<Select
						label="Filter by action"
						options={ACTION_FILTERS}
						value={filters.action}
						onValueChange={(value) => setFilters({ ...filters, action: value as ActionFilter })}
					/>
					<Select
						label="Filter by source"
						options={SOURCE_FILTERS}
						value={filters.source}
						onValueChange={(value) => setFilters({ ...filters, source: value as SourceFilter })}
					/>
					<Select
						label="Filter by status"
						options={STATUS_FILTERS}
						value={filters.status}
						onValueChange={(value) => setFilters({ ...filters, status: value as StatusFilter })}
					/>
				</ListToolbar>
				<DataTable
					label="IP rules"
					columns={columns(refresh)}
					rows={filterRules(listing.rules, filters)}
					rowKey={(rule) => rule.id}
					fetching={query.isFetching}
					filtered={isFiltered(filters)}
					onClearFilters={() => setFilters(NO_FILTERS)}
					empty={<EmptyState level={3} title="No IP rules" description="Every address can reach Gameweaver." />}
					viewKey={JSON.stringify(filters)}
				/>
			</Section>

			<Section title="Automatic blocks" flush>
				<div className={classes.block}>
					<Text tone="muted" size="sm">
						Addresses with too many failed sign-ins or registrations are blocked for a while; the <code>security.autoblock</code> settings set how
						many and for how long.
					</Text>
					{blocks.length === 0 ? <Text>No address is blocked right now.</Text> : null}
				</div>
				{blocks.length === 0 ? null : (
					<ul className={classes.list} aria-label="Blocked addresses">
						{blocks.map((rule) => (
							<li key={rule.id} className={`${classes.block} ${classes.stretch}`}>
								<div className={classes.between}>
									<span>
										<code>{rule.cidr}</code> blocked until {expiryText(rule)}
									</span>
									<RemoveRuleButton rule={rule} onRemoved={refresh} />
								</div>
							</li>
						))}
					</ul>
				)}
			</Section>
		</AdminPage>
	);
}
