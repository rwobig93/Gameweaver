import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { MdAdd, MdDns } from "react-icons/md";
import { EmptyState, ErrorState, SectionHeader, Skeleton } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { AttentionList } from "./AttentionList";
import { dashboardApi, type GameItem, type ServerScope } from "./api";
import classes from "./Dashboard.module.css";
import { hrefs } from "./format";
import { HostCard } from "./HostCard";
import { TopicWatch, useStableOrder } from "./Live";
import { ServerCard } from "./ServerCard";
import { SummaryTiles } from "./SummaryTiles";

const FALLBACK_REFRESH_MS = 30_000;

function describe(error: unknown): { message: string; requestId?: string } {
	return error instanceof ApiError
		? { message: error.message, ...(error.requestId ? { requestId: error.requestId } : {}) }
		: { message: "The dashboard could not be loaded" };
}

function Loading({ label }: { label: string }) {
	return (
		<div role="status" aria-label={label} className={classes.loading}>
			<Skeleton shape="block" />
		</div>
	);
}

function ServerSection({ scope, title, games }: { scope: ServerScope; title: string; games: Map<string, GameItem> }) {
	const query = useQuery({ queryKey: queryKeys.dashboard.servers(scope), queryFn: () => dashboardApi.servers(scope) });
	const { ordered, holdProps } = useStableOrder(query.data ?? []);
	return (
		<section>
			<SectionHeader title={title} tone={scope === "favorites" ? "secondary" : "primary"} />
			{query.isPending ? (
				<Loading label={`Loading ${title.toLowerCase()}`} />
			) : query.isError ? (
				<ErrorState {...describe(query.error)} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : ordered.length === 0 ? (
				scope === "owned" ? (
					<EmptyState
						title="No servers yet"
						description="Create a game server on one of your hosts."
						icon={<MdAdd />}
						action={
							<Link to={hrefs.newServer as never} className={classes.cta}>
								Create a server
							</Link>
						}
					/>
				) : (
					<p className={classes.muted}>Mark a server as a favourite to pin it here.</p>
				)
			) : (
				<ul className={classes.grid} {...holdProps}>
					{ordered.map((server) => (
						<ServerCard key={server.id} server={server} game={games.get(server.game_id)} />
					))}
				</ul>
			)}
		</section>
	);
}

function HostSection() {
	const query = useQuery({ queryKey: queryKeys.dashboard.hosts(), queryFn: () => dashboardApi.hosts() });
	const { ordered, holdProps } = useStableOrder(query.data ?? []);
	return (
		<section>
			<SectionHeader title="Your hosts" tone="tertiary" />
			{query.isPending ? (
				<Loading label="Loading hosts" />
			) : query.isError ? (
				<ErrorState {...describe(query.error)} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : ordered.length === 0 ? (
				<EmptyState
					title="No hosts yet"
					description="A host runs your game servers. Enroll the first one to get started."
					icon={<MdDns />}
					action={
						<Link to="/hosts" className={classes.cta}>
							Add your first host
						</Link>
					}
				/>
			) : (
				<ul className={classes.grid} {...holdProps}>
					{ordered.map((host) => (
						<HostCard key={host.id} host={host} />
					))}
				</ul>
			)}
		</section>
	);
}

export function DashboardPage() {
	const summary = useQuery({ queryKey: queryKeys.dashboard.summary(), queryFn: () => dashboardApi.summary(), refetchInterval: FALLBACK_REFRESH_MS });
	const gameList = useQuery({ queryKey: queryKeys.dashboard.games(), queryFn: () => dashboardApi.games() });
	const games = new Map((gameList.data ?? []).map((game) => [game.id, game]));

	return (
		<div className={classes.page}>
			<h1 className={classes.title}>Dashboard</h1>
			<section>
				<SectionHeader title="Status" tone="primary" />
				{summary.isPending ? (
					<Loading label="Loading summary" />
				) : summary.isError ? (
					<ErrorState {...describe(summary.error)} onRetry={() => void summary.refetch()} retryPending={summary.isFetching} />
				) : (
					<>
						<SummaryTiles summary={summary.data} />
						<AttentionList items={summary.data.attention} />
						{[...new Set(summary.data.attention.map((item) => `${item.entity_kind}:${item.entity_id}`))].map((topic) => (
							<TopicWatch key={topic} topic={topic} />
						))}
					</>
				)}
			</section>
			<ServerSection scope="favorites" title="Favourites" games={games} />
			<ServerSection scope="owned" title="Your servers" games={games} />
			<HostSection />
		</div>
	);
}
