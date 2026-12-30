import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { MdAdd, MdDns } from "react-icons/md";
import { CardGrid } from "@/components/data";
import { PageHeader, PageLayout, Section } from "@/components/layout";
import { Button, ErrorState, Skeleton, Text } from "@/components/ui";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { GuideEmptyState } from "@/features/shell/GuideEmptyState";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { AttentionList } from "./AttentionList";
import { dashboardApi, type GameItem, type ServerScope } from "./api";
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
		<div role="status" aria-label={label}>
			<Skeleton shape="block" />
		</div>
	);
}

function ServerSection({ scope, title, games }: { scope: ServerScope; title: string; games: Map<string, GameItem> }) {
	const query = useQuery({ queryKey: queryKeys.dashboard.servers(scope), queryFn: () => dashboardApi.servers(scope) });
	const { ordered, holdProps } = useStableOrder(query.data ?? []);
	return (
		<Section title={title} tone={scope === "favorites" ? "secondary" : "primary"}>
			{query.isPending ? (
				<Loading label={`Loading ${title.toLowerCase()}`} />
			) : query.isError ? (
				<ErrorState {...describe(query.error)} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : ordered.length === 0 ? (
				scope === "owned" ? (
					<GuideEmptyState
						guide="docs/user/first-game-server.md"
						level={3}
						title="No servers yet"
						description="Create a game server on one of your hosts."
						icon={<MdAdd />}
						action={
							<Button asChild>
								<Link to={hrefs.newServer as never}>Create a server</Link>
							</Button>
						}
					/>
				) : (
					<Text tone="muted">Mark a server as a favorite to pin it here.</Text>
				)
			) : (
				<CardGrid {...holdProps}>
					{ordered.map((server) => (
						<ServerCard key={server.id} server={server} game={games.get(server.game_id)} />
					))}
				</CardGrid>
			)}
		</Section>
	);
}

function HostSection() {
	const query = useQuery({ queryKey: queryKeys.dashboard.hosts(), queryFn: () => dashboardApi.hosts() });
	const { ordered, holdProps } = useStableOrder(query.data ?? []);
	return (
		<Section title="Your hosts" tone="tertiary">
			{query.isPending ? (
				<Loading label="Loading hosts" />
			) : query.isError ? (
				<ErrorState {...describe(query.error)} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : ordered.length === 0 ? (
				<GuideEmptyState
					guide="docs/user/hosts.md"
					level={3}
					title="No hosts yet"
					description="A host runs your game servers. Enroll the first one to get started."
					icon={<MdDns />}
					action={
						<Button asChild>
							<Link to="/hosts">Add your first host</Link>
						</Button>
					}
				/>
			) : (
				<CardGrid {...holdProps}>
					{ordered.map((host) => (
						<HostCard key={host.id} host={host} />
					))}
				</CardGrid>
			)}
		</Section>
	);
}

export function DashboardPage() {
	const summary = useQuery({ queryKey: queryKeys.dashboard.summary(), queryFn: () => dashboardApi.summary(), refetchInterval: FALLBACK_REFRESH_MS });
	const gameList = useQuery({ queryKey: queryKeys.dashboard.games(), queryFn: () => dashboardApi.games() });
	const games = new Map((gameList.data ?? []).map((game) => [game.id, game]));
	const breadcrumbs = useBreadcrumbs();

	return (
		<PageLayout>
			<PageHeader title="Dashboard" breadcrumbs={breadcrumbs} />
			<Section title="Status">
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
			</Section>
			<ServerSection scope="favorites" title="Favorites" games={games} />
			<ServerSection scope="owned" title="Your servers" games={games} />
			<HostSection />
		</PageLayout>
	);
}
