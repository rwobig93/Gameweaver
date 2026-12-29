import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { renderWithApp } from "@/test/renderApp";
import { DiscoveryReview } from "./DiscoveryReview";
import { type DiscoveryOverview, discoveryApi } from "./discoveryApi";

function overview(overrides: Partial<DiscoveryOverview> = {}): DiscoveryOverview {
	return {
		game_id: "g1",
		default_profile_id: "p1",
		default_profile_version: 4,
		launch_missing_for: ["windows"],
		reports: [
			{
				id: "r1",
				server_id: "s1",
				host_os: "windows",
				state: "pending",
				created_at: "2026-12-19T10:00:00Z",
				resolved_at: null,
				truncated: false,
				skipped: 0,
				file_count: 3,
				missing_programs: [],
				executables: [
					{ path: "GameServer.exe", confidence: 85, reasons: ["name contains `server`"], interpreter: null, suggested_key: "server" },
					{ path: "Game.exe", confidence: 30, reasons: [], interpreter: null, suggested_key: "server" },
				],
				configs: [
					{ path: "Config/server.ini", size_bytes: 120, format: "ini", content: "ini", confidence: 85, suggested_key: "cfg_config_server_ini" },
				],
			},
		],
		...overrides,
	};
}

describe("DiscoveryReview", () => {
	beforeEach(() => {
		vi.spyOn(discoveryApi, "servers").mockResolvedValue([]);
	});
	afterEach(() => vi.restoreAllMocks());

	it("applies nothing until the picks are reviewed and confirmed", async () => {
		vi.spyOn(discoveryApi, "overview").mockResolvedValue(overview());
		const preview = vi.spyOn(discoveryApi, "preview").mockResolvedValue({
			profile_id: "p1",
			profile_kind: "default",
			profile_version: 4,
			launch: { key: "server", os: "windows", executable: "GameServer.exe", interpreter: null, args: ["-log"] },
			program: null,
			resources: [{ key: "cfg_config_server_ini", path: "Config/server.ini", content: "ini" }],
		});
		const accept = vi.spyOn(discoveryApi, "accept").mockResolvedValue();
		await renderWithApp(<DiscoveryReview gameId="g1" />);

		expect(await screen.findByText(/no start-up step for windows/)).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Review changes" })).toBeDisabled();

		await userEvent.click(screen.getByRole("radio", { name: /GameServer\.exe/ }));
		await userEvent.click(screen.getByRole("button", { name: "Add argument" }));
		await userEvent.type(screen.getByLabelText("Argument 1"), "-log");
		await userEvent.click(screen.getByRole("switch", { name: /Config\/server\.ini/ }));
		await userEvent.click(screen.getByRole("button", { name: "Review changes" }));

		expect(preview).toHaveBeenCalledWith("g1", "r1", {
			launch: { path: "GameServer.exe", key: "server", args: ["-log"] },
			configs: [{ path: "Config/server.ini", key: "cfg_config_server_ini", content: "ini" }],
		});
		expect(accept).not.toHaveBeenCalled();

		const dialog = await screen.findByRole("dialog", { name: "Add to the default profile" });
		expect(within(dialog).getByText("GameServer.exe")).toBeInTheDocument();
		await userEvent.click(within(dialog).getByRole("button", { name: "Add to default profile" }));
		await waitFor(() => expect(accept).toHaveBeenCalledTimes(1));
		expect(accept.mock.calls[0]?.[3]).toBe(4);
	});

	it("keeps an argument with spaces as one argument and drops blank ones", async () => {
		vi.spyOn(discoveryApi, "overview").mockResolvedValue(overview());
		const preview = vi.spyOn(discoveryApi, "preview").mockResolvedValue({
			profile_id: "p1",
			profile_kind: "default",
			profile_version: 4,
			launch: null,
			program: null,
			resources: [],
		});
		await renderWithApp(<DiscoveryReview gameId="g1" />);
		await userEvent.click(await screen.findByRole("radio", { name: /GameServer\.exe/ }));
		const add = screen.getByRole("button", { name: "Add argument" });
		await userEvent.click(add);
		await userEvent.type(screen.getByLabelText("Argument 1"), "-name=My Server");
		await userEvent.click(add);
		await userEvent.click(add);
		await userEvent.type(screen.getByLabelText("Argument 3"), "-log");
		await userEvent.click(screen.getByRole("button", { name: "Remove argument 3" }));
		await userEvent.click(screen.getByRole("button", { name: "Review changes" }));
		expect(preview.mock.calls[0]?.[2].launch?.args).toEqual(["-name=My Server"]);
	});

	it("adds to the server's own profile when the game follows a catalog", async () => {
		vi.spyOn(discoveryApi, "overview").mockResolvedValue(overview());
		vi.spyOn(discoveryApi, "preview").mockResolvedValue({
			profile_id: "p9",
			profile_kind: "server",
			profile_version: 7,
			launch: null,
			program: null,
			resources: [],
		});
		const accept = vi.spyOn(discoveryApi, "accept").mockResolvedValue();
		await renderWithApp(<DiscoveryReview gameId="g1" />);
		await userEvent.click(await screen.findByRole("radio", { name: /GameServer\.exe/ }));
		await userEvent.click(screen.getByRole("button", { name: "Review changes" }));
		const dialog = await screen.findByRole("dialog", { name: "Add to the server's own profile" });
		await userEvent.click(within(dialog).getByRole("button", { name: "Add to the server's profile" }));
		await waitFor(() => expect(accept.mock.calls[0]?.[3]).toBe(7));
	});

	it("dismisses a report without touching the profile", async () => {
		vi.spyOn(discoveryApi, "overview").mockResolvedValue(overview());
		const dismiss = vi.spyOn(discoveryApi, "dismiss").mockResolvedValue();
		const accept = vi.spyOn(discoveryApi, "accept").mockResolvedValue();
		await renderWithApp(<DiscoveryReview gameId="g1" />);
		await userEvent.click(await screen.findByRole("button", { name: "Dismiss" }));
		await waitFor(() => expect(dismiss).toHaveBeenCalledWith("g1", "r1"));
		expect(accept).not.toHaveBeenCalled();
	});

	it("shows nothing to a user who may not manage games", async () => {
		vi.spyOn(discoveryApi, "overview").mockRejectedValue(new ApiError(403, "forbidden", "no", ""));
		const { container } = await renderWithApp(<DiscoveryReview gameId="g1" />);
		await waitFor(() => expect(screen.queryByRole("status", { name: /loading/i })).not.toBeInTheDocument());
		expect(container.querySelector("section")).toBeNull();
	});

	it("does not offer executables when the default profile already launches on that OS", async () => {
		vi.spyOn(discoveryApi, "overview").mockResolvedValue(overview({ launch_missing_for: [] }));
		await renderWithApp(<DiscoveryReview gameId="g1" />);
		expect(await screen.findByText(/already has a start-up step for windows/)).toBeInTheDocument();
		expect(screen.queryByRole("radio")).not.toBeInTheDocument();
	});

	it("keeps accepting off while the page holds unsaved edits", async () => {
		vi.spyOn(discoveryApi, "overview").mockResolvedValue(overview());
		await renderWithApp(<DiscoveryReview gameId="g1" disabled />);
		await userEvent.click(await screen.findByRole("switch", { name: /Config\/server\.ini/ }));
		expect(screen.getByRole("button", { name: "Review changes" })).toBeDisabled();
	});
});
