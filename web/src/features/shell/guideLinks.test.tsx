import { screen, waitFor, within } from "@testing-library/react";
import { type DashboardSummary, dashboardApi } from "@/features/dashboard/api";
import { DashboardPage } from "@/features/dashboard/DashboardPage";
import { gamesApi } from "@/features/games/api";
import { catalogApi } from "@/features/games/catalogApi";
import { GamesPage } from "@/features/games/GamesPage";
import { hostsApi } from "@/features/hosts/api";
import { HostsPage } from "@/features/hosts/HostsPage";
import { serversApi } from "@/features/servers/api";
import { ServersPage } from "@/features/servers/ServersPage";
import { type UpdateStatus, updatesApi } from "@/features/updates/api";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";

vi.mock("@/lib/ws/useTopic", () => ({ useTopic: () => ({ kind: "live", lastSeenAt: 1 }) }));

const GUIDES = Object.keys(import.meta.glob("../../../../docs/user/*.md")).map((path) => path.slice(path.indexOf("docs/user/")));
const BASE = "https://github.com/rwobig93/Gameweaver/blob";
const NONE = { items: [], page: 1, per_page: 50, total: 0 };

async function guideLink(emptyTitle: string): Promise<HTMLElement> {
	const empty = await screen.findByRole("region", { name: emptyTitle });
	return within(empty).getByRole("link", { name: "Read the documentation (opens in a new tab)" });
}

function expectGuide(link: HTMLElement, ref: string, page: string): void {
	expect(GUIDES).toContain(page);
	expect(link).toHaveAttribute("href", `${BASE}/${ref}/${page}`);
	expect(link).toHaveAttribute("target", "_blank");
	expect(link).toHaveAttribute("rel", "noreferrer");
}

describe("guide links of empty pages", () => {
	beforeEach(() => {
		localStorage.clear();
		vi.spyOn(gamesApi, "list").mockResolvedValue(NONE);
		vi.spyOn(catalogApi, "updates").mockResolvedValue([]);
		vi.spyOn(hostsApi, "list").mockResolvedValue(NONE);
		vi.spyOn(hostsApi, "all").mockResolvedValue([]);
		vi.spyOn(hostsApi, "serverCounts").mockResolvedValue(new Map());
		vi.spyOn(serversApi, "list").mockResolvedValue(NONE);
		vi.spyOn(dashboardApi, "summary").mockResolvedValue({
			servers: { total: 0, running: 0, stopped: 0, crashed: 0, updating: 0 },
			hosts: { total: 0, online: 0, offline: 0, update_available: 0 },
			running_activities: 0,
			failed_activities_24h: 0,
			attention: [],
		} as DashboardSummary);
		vi.spyOn(dashboardApi, "servers").mockResolvedValue([]);
		vi.spyOn(dashboardApi, "hosts").mockResolvedValue([]);
		vi.spyOn(dashboardApi, "games").mockResolvedValue([]);
	});
	afterEach(() => vi.restoreAllMocks());

	it.each([
		["Games", <GamesPage key="games" />, "No games", "docs/user/games.md"],
		["Hosts", <HostsPage key="hosts" />, "No hosts", "docs/user/hosts.md"],
		["Servers", <ServersPage key="servers" />, "No game servers", "docs/user/game-servers.md"],
		["Dashboard servers", <DashboardPage key="owned" />, "No servers yet", "docs/user/first-game-server.md"],
		["Dashboard hosts", <DashboardPage key="hosts" />, "No hosts yet", "docs/user/hosts.md"],
	])("%s links to its guide on main without the running version", async (_name, ui, title, page) => {
		const status = vi.spyOn(updatesApi, "status");
		await renderWithApp(ui, "/", fakeSession());

		expectGuide(await guideLink(title), "main", page);
		expect(status).not.toHaveBeenCalled();
	});

	it.each([
		["1.4.2", "v1.4.2"],
		["0.0.0", "main"],
		["1.4.2-rc.1", "main"],
		["1.4.2/../../evil", "main"],
	])("links version %s to %s for those who may read it", async (version, ref) => {
		const status = vi.spyOn(updatesApi, "status").mockResolvedValue({ current_version: version } as UpdateStatus);
		await renderWithApp(<GamesPage />, "/", fakeSession({ verbs: ["system.update"] }));

		await waitFor(() => expect(status).toHaveBeenCalled());
		const link = await guideLink("No games");
		await waitFor(() => expectGuide(link, ref, "docs/user/games.md"));
	});
});
