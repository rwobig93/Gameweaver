import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { jobsApi } from "@/features/admin/jobs/api";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { gamesApi } from "./api";
import { SteamSyncActions } from "./SteamSyncActions";

const noRuns = { items: [], page: 1, per_page: 1, total: 0 };

afterEach(() => vi.restoreAllMocks());

describe("SteamSyncActions", () => {
	it("starts the sync and leads to its run", async () => {
		vi.spyOn(jobsApi, "runs").mockResolvedValue(noRuns);
		const sync = vi.spyOn(gamesApi, "syncSteam").mockResolvedValue("r5");
		const { router } = await renderWithApp(<SteamSyncActions />, "/", fakeSession({ verbs: ["game.manage"] }));
		await userEvent.click(await screen.findByRole("button", { name: "Sync Steam catalog" }));
		await waitFor(() => expect(sync).toHaveBeenCalled());
		await waitFor(() => expect(router.state.location.pathname).toBe("/admin/jobs/runs/r5"));
	});

	it("shows nothing and asks nothing without game.manage", async () => {
		const runs = vi.spyOn(jobsApi, "runs").mockResolvedValue(noRuns);
		await renderWithApp(<SteamSyncActions />, "/", fakeSession({ verbs: ["game.view"] }));
		expect(screen.queryByRole("button", { name: "Sync Steam catalog" })).not.toBeInTheDocument();
		expect(runs).not.toHaveBeenCalled();
	});
});
